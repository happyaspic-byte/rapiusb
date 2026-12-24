use std::{io, net::SocketAddr, sync::Arc};

use rapiusb_core::DiscoveryBeacon;
use tokio::{net::UdpSocket, task::JoinHandle};

use crate::store::SqliteStore;

pub const DISCOVERY_MAGIC: &[u8] = b"RAPIUSB_DISCOVER_V1?";

pub async fn spawn_discovery_responder(
    bind_addr: SocketAddr,
    store: Arc<SqliteStore>,
    api_port: u16,
    data_port: u16,
    tls_cert_sha256: String,
) -> io::Result<(SocketAddr, JoinHandle<()>)> {
    let socket = UdpSocket::bind(bind_addr).await?;
    let local_addr = socket.local_addr()?;
    let handle = tokio::spawn(async move {
        let mut buf = [0u8; 512];
        while let Ok((n, peer)) = socket.recv_from(&mut buf).await {
            let trimmed = buf[..n].trim_ascii();
            if trimmed != DISCOVERY_MAGIC {
                continue;
            }
            let server_name = store
                .server_name()
                .unwrap_or_else(|_| "RapiUSB Server".into());
            let beacon = DiscoveryBeacon {
                service: "rapiusb".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                server_id: store.server_id().to_owned(),
                server_name,
                api_port,
                data_port,
                tls_cert_sha256: tls_cert_sha256.clone(),
            };
            if let Ok(payload) = serde_json::to_vec(&beacon) {
                let _ = socket.send_to(&payload, peer).await;
            }
        }
    });
    Ok((local_addr, handle))
}
