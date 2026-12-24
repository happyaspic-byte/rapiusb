use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use rapiusb_core::{BlockDeviceInfo, BlockReason, MountEntry};

use crate::probe::{SysfsProbeConfig, read_trimmed};

type DevNumber = (u32, u32);

#[derive(Debug, Clone)]
struct RawBlock {
    name: String,
    major: u32,
    minor: u32,
    is_partition: bool,
    size_bytes: Option<u64>,
    holders: Vec<String>,
}

fn malformed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid mountinfo or block device number",
    )
}

fn parse_dev_number(s: &str) -> io::Result<DevNumber> {
    let (a, b) = s.split_once(':').ok_or_else(malformed)?;
    Ok((
        a.parse().map_err(|_| malformed())?,
        b.parse().map_err(|_| malformed())?,
    ))
}

pub fn unescape_mountinfo(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            match &bytes[i + 1..i + 4] {
                b"040" => {
                    out.push(b' ');
                    i += 4;
                    continue;
                }
                b"011" => {
                    out.push(b'\t');
                    i += 4;
                    continue;
                }
                b"012" => {
                    out.push(b'\n');
                    i += 4;
                    continue;
                }
                b"134" => {
                    out.push(b'\\');
                    i += 4;
                    continue;
                }
                _ => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn collect_blocks(
    sys_root: &Path,
    canonical_usb: &Path,
) -> io::Result<BTreeMap<DevNumber, RawBlock>> {
    let mut result = BTreeMap::new();
    let block_dir = sys_root.join("class/block");
    for entry in fs::read_dir(&block_dir)? {
        let entry = entry?;
        let link_path = entry.path();
        let resolved = link_path.canonicalize()?;
        if !resolved.starts_with(canonical_usb) {
            continue;
        }
        let (major, minor) = parse_dev_number(&read_trimmed(&resolved, "dev")?)?;
        let name = entry.file_name().into_string().map_err(|_| malformed())?;
        let size_bytes = match read_trimmed(&resolved, "size") {
            Ok(s) => Some(
                s.parse::<u64>()
                    .map_err(|_| malformed())?
                    .saturating_mul(512),
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let is_partition = resolved.join("partition").try_exists()?
            || resolved
                .parent()
                .is_some_and(|parent| parent.join("dev").exists());

        let mut holders = Vec::new();
        let holders_dir = block_dir.join(&name).join("holders");
        if holders_dir.try_exists()? {
            for holder in fs::read_dir(holders_dir)? {
                let holder = holder?;
                holders.push(holder.file_name().to_string_lossy().into_owned());
            }
            holders.sort_unstable();
        }

        result.insert(
            (major, minor),
            RawBlock {
                name,
                major,
                minor,
                is_partition,
                size_bytes,
                holders,
            },
        );
    }
    Ok(result)
}

fn resolve_dev_node<'a>(
    decoded_source: &str,
    dev_root: &Path,
    blocks: &'a BTreeMap<DevNumber, RawBlock>,
) -> io::Result<Option<&'a str>> {
    let Some(node) = decoded_source.strip_prefix("/dev/") else {
        return Ok(None);
    };
    if node.contains('/') || node == "root" {
        let candidate = if dev_root != Path::new("/dev") {
            let rebased = dev_root.join(node);
            if rebased.exists() {
                rebased
            } else {
                PathBuf::from(decoded_source)
            }
        } else {
            PathBuf::from(decoded_source)
        };
        let resolved = fs::canonicalize(candidate)?;
        let rel = resolved
            .strip_prefix(dev_root)
            .or_else(|_| resolved.strip_prefix("/dev"))
            .ok();
        Ok(rel.and_then(|p| {
            blocks
                .values()
                .find(|b| Path::new(&b.name) == p)
                .map(|b| b.name.as_str())
        }))
    } else {
        Ok(blocks
            .values()
            .find(|b| b.name == node)
            .map(|b| b.name.as_str()))
    }
}

pub(crate) fn inspect_storage(
    cfg: &SysfsProbeConfig,
    canonical_usb: &Path,
    is_storage: bool,
) -> io::Result<(Vec<BlockDeviceInfo>, Option<BlockReason>)> {
    let raw_blocks = collect_blocks(&cfg.sys_root, canonical_usb)?;
    if is_storage && raw_blocks.is_empty() {
        return Err(io::Error::other("storage has no visible block device"));
    }

    let text = fs::read_to_string(&cfg.mountinfo_path)?;
    let mut saw_root = false;
    let mut all_mounts: Vec<MountEntry> = Vec::new();
    let mut mounts_by_block: BTreeMap<String, Vec<MountEntry>> = BTreeMap::new();

    for line in text.lines() {
        let (left, right) = line.split_once(" - ").ok_or_else(malformed)?;
        let mut fields = left.split_ascii_whitespace();
        let number = parse_dev_number(fields.nth(2).ok_or_else(malformed)?)?;
        let raw_target = fields.nth(1).ok_or_else(malformed)?;
        let mut details = right.split_ascii_whitespace();
        let fstype = details.next().ok_or_else(malformed)?;
        let raw_source = details.next().ok_or_else(malformed)?;
        if !raw_target.starts_with('/') || fields.next().is_none() || details.next().is_none() {
            return Err(malformed());
        }
        saw_root |= raw_target == "/";

        let decoded_source = unescape_mountinfo(raw_source);
        let mut matched_name = raw_blocks.get(&number).map(|b| b.name.as_str());
        if matched_name.is_none() && number.0 == 0 && !raw_blocks.is_empty() {
            matched_name = resolve_dev_node(&decoded_source, &cfg.dev_root, &raw_blocks)?;
        }

        if let Some(device_name) = matched_name {
            let entry = MountEntry {
                device: device_name.to_owned(),
                source: decoded_source,
                target: unescape_mountinfo(raw_target),
                fstype: fstype.to_owned(),
                is_root: raw_target == "/",
            };
            mounts_by_block
                .entry(device_name.to_owned())
                .or_default()
                .push(entry.clone());
            all_mounts.push(entry);
        }
    }

    if !saw_root {
        return Err(malformed());
    }

    let mut swap_devices: Vec<String> = Vec::new();
    let mut swap_names: BTreeMap<String, bool> = BTreeMap::new();
    if let Some(swaps_path) = &cfg.swaps_path
        && !raw_blocks.is_empty()
    {
        match fs::read_to_string(swaps_path) {
            Ok(swaps_text) => {
                for line in swaps_text.lines().skip(1) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let raw_file = trimmed
                        .split_ascii_whitespace()
                        .next()
                        .ok_or_else(malformed)?;
                    let decoded_file = unescape_mountinfo(raw_file);
                    if let Some(name) = resolve_dev_node(&decoded_file, &cfg.dev_root, &raw_blocks)?
                    {
                        let full = format!("/dev/{name}");
                        if !swap_names.contains_key(name) {
                            swap_names.insert(name.to_owned(), true);
                            swap_devices.push(full);
                        }
                    }
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && swaps_path == Path::new("/proc/swaps") => {}
            Err(e) => return Err(e),
        }
    }

    // Re-verify block device topology did not mutate mid-scan.
    let after_blocks = collect_blocks(&cfg.sys_root, canonical_usb)?;
    let before_keys: Vec<_> = raw_blocks.iter().map(|(k, v)| (*k, &v.name)).collect();
    let after_keys: Vec<_> = after_blocks.iter().map(|(k, v)| (*k, &v.name)).collect();
    if before_keys != after_keys {
        return Err(io::Error::other("block devices changed"));
    }

    let mut block_infos: Vec<BlockDeviceInfo> = raw_blocks
        .into_values()
        .map(|b| BlockDeviceInfo {
            mounts: mounts_by_block.remove(&b.name).unwrap_or_default(),
            in_swap: swap_names.contains_key(&b.name),
            name: b.name,
            major: b.major,
            minor: b.minor,
            is_partition: b.is_partition,
            size_bytes: b.size_bytes,
            holders: b.holders,
        })
        .collect();
    block_infos.sort_by(|a, b| a.name.cmp(&b.name));

    let reason = if !all_mounts.is_empty() {
        Some(BlockReason::Mounted { mounts: all_mounts })
    } else if !swap_devices.is_empty() {
        Some(BlockReason::SwapActive {
            devices: swap_devices,
        })
    } else {
        block_infos
            .iter()
            .find(|b| !b.holders.is_empty())
            .map(|held| BlockReason::HoldersActive {
                device: held.name.clone(),
                holders: held.holders.clone(),
            })
    };

    Ok((block_infos, reason))
}
