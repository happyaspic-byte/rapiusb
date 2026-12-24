use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub fn is_valid_bus_id(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    name.split_once('-')
        .is_some_and(|(bus, ports)| digits(bus) && ports.split('.').all(digits))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceFingerprint {
    pub bus_id: String,
    pub devnum: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial: Option<String>,
    pub sysfs_realpath: String,
}

impl DeviceFingerprint {
    pub fn instance_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(
            format!(
                "{}|{}|{:04x}:{:04x}|{}|{}",
                self.bus_id,
                self.devnum,
                self.vendor_id,
                self.product_id,
                self.serial.as_deref().unwrap_or(""),
                self.sysfs_realpath
            )
            .as_bytes(),
        );
        let digest = hasher.finalize();
        format!("dev_{}", hex::encode(&digest[..8]))
    }

    pub fn policy_key(&self) -> String {
        format!(
            "{:04x}:{:04x}:{}",
            self.vendor_id,
            self.product_id,
            self.serial.as_deref().unwrap_or("*")
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountEntry {
    pub device: String,
    pub source: String,
    pub target: String,
    pub fstype: String,
    pub is_root: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDeviceInfo {
    pub name: String,
    pub major: u32,
    pub minor: u32,
    pub is_partition: bool,
    pub size_bytes: Option<u64>,
    pub mounts: Vec<MountEntry>,
    pub in_swap: bool,
    pub holders: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BlockReason {
    Hub,
    Mounted {
        mounts: Vec<MountEntry>,
    },
    SwapActive {
        devices: Vec<String>,
    },
    HoldersActive {
        device: String,
        holders: Vec<String>,
    },
    PolicyDenied {
        reason: String,
    },
    Occupied {
        session_id: String,
        client_id: String,
        client_name: String,
    },
    RecoveryPending {
        reason: String,
    },
    Unknown {
        detail: String,
    },
}

impl BlockReason {
    pub fn cli_text(&self) -> String {
        match self {
            Self::Hub => "BLOCKED: hub".into(),
            Self::Mounted { mounts } => {
                let parts: Vec<String> = mounts
                    .iter()
                    .map(|m| {
                        let label = if m.is_root { " (root)" } else { "" };
                        format!(
                            "mounted /dev/{} at {}{label}",
                            m.device,
                            m.target.escape_debug()
                        )
                    })
                    .collect();
                format!("BLOCKED: {}", parts.join("; "))
            }
            Self::SwapActive { devices } => {
                format!("BLOCKED: swap active on {}", devices.join(", "))
            }
            Self::HoldersActive { device, holders } => {
                format!(
                    "BLOCKED: unknown (block device {device} has holders: {})",
                    holders.join(",")
                )
            }
            Self::PolicyDenied { reason } => format!("BLOCKED: policy ({reason})"),
            Self::Occupied { client_name, .. } => format!("BLOCKED: occupied by {client_name}"),
            Self::RecoveryPending { reason } => format!("BLOCKED: recovery ({reason})"),
            Self::Unknown { detail } => format!("BLOCKED: unknown ({detail})"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceLifecycleState {
    Discovered,
    Available,
    Blocked,
    Reserved,
    Connecting,
    InUse,
    Disconnecting,
    Recovery,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsbDeviceSnapshot {
    pub instance_id: String,
    pub policy_key: String,
    pub bus_id: String,
    pub devnum: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub speed_mbps: f64,
    pub device_class: u16,
    pub interface_classes: Vec<u16>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,
    pub driver: Option<String>,
    pub is_storage: bool,
    pub blocks: Vec<BlockDeviceInfo>,
    pub safety_block: Option<BlockReason>,
}

impl UsbDeviceSnapshot {
    pub fn vid_pid(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor_id, self.product_id)
    }

    pub fn default_display_name(&self) -> String {
        match (
            self.manufacturer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            self.product
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            (Some(m), Some(p)) if p.to_ascii_lowercase().starts_with(&m.to_ascii_lowercase()) => {
                p.to_owned()
            }
            (Some(m), Some(p)) => format!("{m} {p}"),
            (None, Some(p)) => p.to_owned(),
            (Some(m), None) => format!("{m} ({})", self.vid_pid()),
            (None, None) => format!("USB Device {}", self.vid_pid()),
        }
    }

    pub fn cli_line(&self) -> String {
        let status = match &self.safety_block {
            Some(reason) => reason.cli_text(),
            None => "NO_MOUNT_FOUND".into(),
        };
        format!(
            "{} {:04x}:{:04x} {} Mbit/s {status}",
            self.bus_id, self.vendor_id, self.product_id, self.speed_mbps
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "entry_kind", rename_all = "snake_case")]
pub enum ProbeEntry {
    Device(Box<UsbDeviceSnapshot>),
    Unreadable { bus_id: String, detail: String },
}

impl ProbeEntry {
    pub fn bus_id(&self) -> &str {
        match self {
            Self::Device(d) => &d.bus_id,
            Self::Unreadable { bus_id, .. } => bus_id,
        }
    }

    pub fn cli_line(&self) -> String {
        match self {
            Self::Device(d) => d.cli_line(),
            Self::Unreadable { bus_id, detail } => format!("{bus_id} BLOCKED: unknown ({detail})"),
        }
    }
}
