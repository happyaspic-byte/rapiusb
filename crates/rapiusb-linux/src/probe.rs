use std::{
    fs, io,
    path::{Path, PathBuf},
};

use rapiusb_core::{
    BlockDeviceInfo, BlockReason, DeviceFingerprint, ProbeEntry, UsbDeviceSnapshot, is_valid_bus_id,
};

use crate::mounts::inspect_storage;

#[derive(Debug, Clone)]
pub struct SysfsProbeConfig {
    pub sys_root: PathBuf,
    pub mountinfo_path: PathBuf,
    pub swaps_path: Option<PathBuf>,
    pub dev_root: PathBuf,
}

impl Default for SysfsProbeConfig {
    fn default() -> Self {
        Self {
            sys_root: PathBuf::from("/sys"),
            mountinfo_path: PathBuf::from("/proc/self/mountinfo"),
            swaps_path: Some(PathBuf::from("/proc/swaps")),
            dev_root: PathBuf::from("/dev"),
        }
    }
}

impl SysfsProbeConfig {
    pub fn for_fixture(root: &Path) -> Self {
        Self {
            sys_root: root.to_path_buf(),
            mountinfo_path: root.join("mountinfo"),
            swaps_path: None,
            dev_root: PathBuf::from("/dev"),
        }
    }
}

#[derive(Debug)]
pub enum ProbeError {
    NotFound,
    Lookup(io::Error),
}

impl From<io::Error> for ProbeError {
    fn from(error: io::Error) -> Self {
        Self::Lookup(error)
    }
}

impl ProbeError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::NotFound => 2,
            Self::Lookup(_) => 1,
        }
    }
}

pub(crate) fn invalid_snapshot() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "incomplete USB snapshot")
}

pub(crate) fn read_trimmed(path: &Path, key: &str) -> io::Result<String> {
    Ok(fs::read_to_string(path.join(key))?.trim().to_owned())
}

fn read_optional(path: &Path, key: &str) -> io::Result<Option<String>> {
    match read_trimmed(path, key) {
        Ok(v) if v.is_empty() => Ok(None),
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_hex_u16(path: &Path, key: &str) -> io::Result<u16> {
    u16::from_str_radix(&read_trimmed(path, key)?, 16).map_err(|_| invalid_snapshot())
}

fn read_u8(path: &Path, key: &str) -> io::Result<u8> {
    read_trimmed(path, key)?
        .parse()
        .map_err(|_| invalid_snapshot())
}

struct BasicHeader {
    devnum: u8,
    speed_mbps: f64,
    vendor_id: u16,
    product_id: u16,
}

impl BasicHeader {
    fn read(path: &Path) -> io::Result<Self> {
        let devnum = read_u8(path, "devnum")?;
        let speed_mbps: f64 = read_trimmed(path, "speed")?
            .parse()
            .map_err(|_| invalid_snapshot())?;
        if !speed_mbps.is_finite() || speed_mbps <= 0.0 || devnum == 0 {
            return Err(invalid_snapshot());
        }
        Ok(Self {
            devnum,
            speed_mbps,
            vendor_id: read_hex_u16(path, "idVendor")?,
            product_id: read_hex_u16(path, "idProduct")?,
        })
    }
}

fn inspect_device_details(
    cfg: &SysfsProbeConfig,
    bus_id: &str,
    path: &Path,
    header: &BasicHeader,
) -> io::Result<UsbDeviceSnapshot> {
    let canonical_usb = path.canonicalize()?;
    let manufacturer = read_optional(path, "manufacturer")?;
    let product = read_optional(path, "product")?;
    let serial = read_optional(path, "serial")?;
    let driver = fs::read_link(path.join("driver"))
        .ok()
        .and_then(|target| target.file_name().map(|s| s.to_string_lossy().into_owned()));

    let fp = DeviceFingerprint {
        bus_id: bus_id.to_owned(),
        devnum: header.devnum,
        vendor_id: header.vendor_id,
        product_id: header.product_id,
        serial: serial.clone(),
        sysfs_realpath: canonical_usb.to_string_lossy().into_owned(),
    };

    let device_class = read_hex_u16(path, "bDeviceClass")?;
    if device_class == 9 {
        return Ok(UsbDeviceSnapshot {
            instance_id: fp.instance_id(),
            policy_key: fp.policy_key(),
            bus_id: bus_id.to_owned(),
            devnum: header.devnum,
            vendor_id: header.vendor_id,
            product_id: header.product_id,
            speed_mbps: header.speed_mbps,
            device_class,
            interface_classes: Vec::new(),
            manufacturer,
            product,
            serial,
            driver,
            is_storage: false,
            blocks: Vec::new(),
            safety_block: Some(BlockReason::Hub),
        });
    }

    let mut is_storage = device_class == 8;
    let expected_ifaces = read_u8(path, "bNumInterfaces")?;
    let mut interface_classes = Vec::new();
    let mut iface_entries = Vec::new();

    for item in fs::read_dir(path)? {
        let item = item?;
        if item.file_name().as_encoded_bytes().contains(&b':') {
            iface_entries.push(item.path());
        }
    }
    iface_entries.sort();

    let mut is_hub_iface = false;
    for iface_path in &iface_entries {
        let iclass = read_hex_u16(iface_path, "bInterfaceClass")?;
        if iclass == 9 {
            is_hub_iface = true;
        } else if iclass == 8 {
            is_storage = true;
        }
        interface_classes.push(iclass);
    }

    if is_hub_iface {
        return Ok(UsbDeviceSnapshot {
            instance_id: fp.instance_id(),
            policy_key: fp.policy_key(),
            bus_id: bus_id.to_owned(),
            devnum: header.devnum,
            vendor_id: header.vendor_id,
            product_id: header.product_id,
            speed_mbps: header.speed_mbps,
            device_class,
            interface_classes,
            manufacturer,
            product,
            serial,
            driver,
            is_storage: false,
            blocks: Vec::new(),
            safety_block: Some(BlockReason::Hub),
        });
    }

    if interface_classes.is_empty() || interface_classes.len() != usize::from(expected_ifaces) {
        return Err(invalid_snapshot());
    }

    let (blocks, safety_block): (Vec<BlockDeviceInfo>, Option<BlockReason>) =
        inspect_storage(cfg, &canonical_usb, is_storage)?;

    if header.devnum != read_u8(path, "devnum")? {
        return Err(invalid_snapshot());
    }

    Ok(UsbDeviceSnapshot {
        instance_id: fp.instance_id(),
        policy_key: fp.policy_key(),
        bus_id: bus_id.to_owned(),
        devnum: header.devnum,
        vendor_id: header.vendor_id,
        product_id: header.product_id,
        speed_mbps: header.speed_mbps,
        device_class,
        interface_classes,
        manufacturer,
        product,
        serial,
        driver,
        is_storage,
        blocks,
        safety_block,
    })
}

pub fn probe_entries(
    cfg: &SysfsProbeConfig,
    filter_bus_id: Option<&str>,
) -> Result<Vec<ProbeEntry>, ProbeError> {
    let mut entries = Vec::new();
    for dir_entry in fs::read_dir(cfg.sys_root.join("bus/usb/devices"))? {
        let dir_entry = dir_entry?;
        let raw_name = dir_entry.file_name();
        let name = raw_name.to_str().ok_or_else(invalid_snapshot)?;
        if !is_valid_bus_id(name) || filter_bus_id.is_some_and(|target| target != name) {
            continue;
        }
        let path = dir_entry.path();
        let entry = match BasicHeader::read(&path) {
            Ok(header) => match inspect_device_details(cfg, name, &path, &header) {
                Ok(snapshot) => ProbeEntry::Device(Box::new(snapshot)),
                Err(e) => {
                    let canonical = path
                        .canonicalize()
                        .unwrap_or_else(|_| path.clone())
                        .to_string_lossy()
                        .into_owned();
                    let fp = DeviceFingerprint {
                        bus_id: name.to_owned(),
                        devnum: header.devnum,
                        vendor_id: header.vendor_id,
                        product_id: header.product_id,
                        serial: read_optional(&path, "serial").ok().flatten(),
                        sysfs_realpath: canonical,
                    };
                    ProbeEntry::Device(Box::new(UsbDeviceSnapshot {
                        instance_id: fp.instance_id(),
                        policy_key: fp.policy_key(),
                        bus_id: name.to_owned(),
                        devnum: header.devnum,
                        vendor_id: header.vendor_id,
                        product_id: header.product_id,
                        speed_mbps: header.speed_mbps,
                        device_class: 0,
                        interface_classes: Vec::new(),
                        manufacturer: read_optional(&path, "manufacturer").ok().flatten(),
                        product: read_optional(&path, "product").ok().flatten(),
                        serial: fp.serial,
                        driver: None,
                        is_storage: false,
                        blocks: Vec::new(),
                        safety_block: Some(BlockReason::Unknown {
                            detail: e.to_string(),
                        }),
                    }))
                }
            },
            Err(e) => ProbeEntry::Unreadable {
                bus_id: name.to_owned(),
                detail: e.to_string(),
            },
        };
        entries.push(entry);
    }

    if entries.is_empty() && filter_bus_id.is_some() {
        return Err(ProbeError::NotFound);
    }
    entries.sort_by(|a, b| a.bus_id().cmp(b.bus_id()));
    Ok(entries)
}

pub fn format_cli_output(entries: &[ProbeEntry]) -> String {
    if entries.is_empty() {
        return "No USB devices".into();
    }
    let mut rows: Vec<String> = entries.iter().map(ProbeEntry::cli_line).collect();
    rows.sort_unstable();
    rows.join("\n")
}
