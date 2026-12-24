use std::{fs, io, net::SocketAddr, path::Path, sync::Arc, time::Duration};

use rapiusb_linux::UsbIpHostBackend;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;

use crate::{session::SessionManager, store::sha256_hex};

#[derive(Clone)]
pub struct ServerTlsIdentity {
    pub cert_der: CertificateDer<'static>,
    pub cert_pem: String,
    pub cert_sha256: String,
    pub acceptor: TlsAcceptor,
}

#[allow(deprecated)]
pub fn ensure_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[allow(deprecated)]
pub fn load_or_generate_tls(data_dir: &Path, hostname: &str) -> Result<ServerTlsIdentity, String> {
    ensure_crypto_provider();
    fs::create_dir_all(data_dir).map_err(|e| format!("tls dir create failed: {e}"))?;
    let cert_der_path = data_dir.join("tls.crt.der");
    let cert_pem_path = data_dir.join("tls.crt.pem");
    let key_der_path = data_dir.join("tls.key.der");

    let (cert_bytes, cert_pem, key_bytes) =
        if cert_der_path.exists() && cert_pem_path.exists() && key_der_path.exists() {
            (
                fs::read(&cert_der_path).map_err(|e| e.to_string())?,
                fs::read_to_string(&cert_pem_path).map_err(|e| e.to_string())?,
                fs::read(&key_der_path).map_err(|e| e.to_string())?,
            )
        } else {
            let mut sans = vec![
                "localhost".to_owned(),
                "127.0.0.1".to_owned(),
                "rapi.local".to_owned(),
            ];
            let trimmed_host = hostname.trim();
            if !trimmed_host.is_empty() && !sans.iter().any(|s| s == trimmed_host) {
                sans.push(trimmed_host.to_owned());
            }
            let certified = rcgen::generate_simple_self_signed(sans)
                .map_err(|e| format!("rcgen self-signed cert failed: {e}"))?;
            let cert_bytes = certified.cert.der().as_ref().to_vec();
            let cert_pem = certified.cert.pem();
            let key_bytes = certified.signing_key.serialize_der();

            fs::write(&cert_der_path, &cert_bytes).map_err(|e| e.to_string())?;
            fs::write(&cert_pem_path, &cert_pem).map_err(|e| e.to_string())?;
            fs::write(&key_der_path, &key_bytes).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&key_der_path, fs::Permissions::from_mode(0o600));
            }
            (cert_bytes, cert_pem, key_bytes)
        };

    let cert_sha256 = sha256_hex(&cert_bytes);
    let cert_der = CertificateDer::from(cert_bytes);
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_bytes));

    let server_cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key_der)
        .map_err(|e| format!("rustls ServerConfig build failed: {e}"))?;

    Ok(ServerTlsIdentity {
        cert_der,
        cert_pem,
        cert_sha256,
        acceptor: TlsAcceptor::from(Arc::new(server_cfg)),
    })
}

async fn read_ticket_line<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> io::Result<String> {
    let mut buf = Vec::with_capacity(96);
    let mut byte = [0u8; 1];
    while buf.len() < 128 {
        let n = stream.read(&mut byte).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF before ticket newline",
            ));
        }
        if byte[0] == b'\n' {
            let line = String::from_utf8(buf)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 ticket line"))?;
            return Ok(line.trim_end_matches('\r').to_owned());
        }
        buf.push(byte[0]);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "ticket preface exceeded 128 bytes",
    ))
}

async fn handle_tunnel_connection(
    tcp: TcpStream,
    peer: SocketAddr,
    tls: ServerTlsIdentity,
    sessions: Arc<SessionManager>,
    host_backend: Arc<dyn UsbIpHostBackend>,
) {
    let _ = tcp.set_nodelay(true);
    let tls_res = tokio::time::timeout(Duration::from_secs(5), tls.acceptor.accept(tcp)).await;
    let mut stream = match tls_res {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            sessions.emit_audit(
                "warn",
                "unauthorized_tunnel_attempt",
                None,
                None,
                None,
                &format!("데이터 포트 비정상 TLS 접근 차단 ({peer}): {e}"),
                None,
            );
            return;
        }
        Err(_) => {
            sessions.emit_audit(
                "warn",
                "unauthorized_tunnel_attempt",
                None,
                None,
                None,
                &format!("데이터 포트 TLS 핸드셰이크 시간 초과 ({peer})"),
                None,
            );
            return;
        }
    };

    let line =
        match tokio::time::timeout(Duration::from_secs(5), read_ticket_line(&mut stream)).await {
            Ok(Ok(l)) => l,
            _ => {
                let _ = stream.write_all(b"ERR unauthorized\n").await;
                let _ = stream.shutdown().await;
                sessions.emit_audit(
                    "warn",
                    "unauthorized_tunnel_attempt",
                    None,
                    None,
                    None,
                    &format!("데이터 포트 티켓 누락/시간 초과 차단 ({peer})"),
                    None,
                );
                return;
            }
        };

    let Some(raw_ticket) = line.strip_prefix("RAPIUSB1 ") else {
        let _ = stream.write_all(b"ERR unauthorized\n").await;
        let _ = stream.shutdown().await;
        sessions.emit_audit(
            "warn",
            "unauthorized_tunnel_attempt",
            None,
            None,
            None,
            &format!("데이터 포트 잘못된 프로토콜 헤더 차단 ({peer})"),
            None,
        );
        return;
    };

    let mut grant = match sessions.consume_tunnel_ticket(raw_ticket).await {
        Ok(g) => g,
        Err(reason) => {
            let _ = stream.write_all(b"ERR unauthorized\n").await;
            let _ = stream.shutdown().await;
            sessions.emit_audit(
                "warn",
                "unauthorized_tunnel_attempt",
                None,
                None,
                None,
                &format!("데이터 포트 유효하지 않은 티켓 차단 ({peer}): {reason}"),
                None,
            );
            return;
        }
    };

    if stream.write_all(b"OK\n").await.is_err() || stream.flush().await.is_err() {
        sessions
            .recover_session(&grant.session_id, "tunnel_handshake_drop")
            .await;
        return;
    }

    let sid = grant.session_id.clone();
    let bridge_fut = host_backend.bridge_import_stream(
        grant.snapshot,
        Box::new(stream),
        grant.tx_counter,
        grant.rx_counter,
    );

    let cancelled = tokio::select! {
        _ = grant.cancel_rx.changed() => true,
        _ = bridge_fut => false,
    };

    if !cancelled {
        // Tunnel dropped without explicit session release -> enter safe recovery.
        sessions.recover_session(&sid, "tunnel_eof").await;
    }
}

pub async fn spawn_tls_tunnel_server(
    listen_addr: SocketAddr,
    tls: ServerTlsIdentity,
    sessions: Arc<SessionManager>,
    host_backend: Arc<dyn UsbIpHostBackend>,
) -> io::Result<(SocketAddr, JoinHandle<()>)> {
    let listener = TcpListener::bind(listen_addr).await?;
    let bound_addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        while let Ok((tcp, peer)) = listener.accept().await {
            let tls_c = tls.clone();
            let sess_c = sessions.clone();
            let backend_c = host_backend.clone();
            tokio::spawn(async move {
                handle_tunnel_connection(tcp, peer, tls_c, sess_c, backend_c).await;
            });
        }
    });
    Ok((bound_addr, handle))
}
