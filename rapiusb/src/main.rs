use std::{net::SocketAddr, path::PathBuf};

use rapiusb_client::{ClientBackendMode, ClientDaemonConfig, start_client_daemon};
use rapiusb_core::is_valid_bus_id;
use rapiusb_linux::{BackendMode, ProbeError, SysfsProbeConfig, format_cli_output, probe_entries};
use rapiusb_server::{ServerConfig, start_server};

#[cfg(test)]
mod tests;

pub(crate) fn scan_with_config(
    cfg: &SysfsProbeConfig,
    id: Option<&str>,
) -> Result<String, ProbeError> {
    let entries = probe_entries(cfg, id)?;
    Ok(format_cli_output(&entries))
}

fn print_usage() {
    eprintln!(
        "usage: rapiusb device list | device inspect BUSID | server [options] | clientd [options]"
    );
}

fn parse_server_args(args: &[String]) -> Result<ServerConfig, String> {
    let mut cfg = ServerConfig::default();
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let next = |idx: &mut usize| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag {
            "--listen" => {
                let v = next(&mut i)?;
                cfg.api_listen = v
                    .parse()
                    .map_err(|e| format!("invalid --listen '{v}': {e}"))?;
            }
            "--data-listen" => {
                let v = next(&mut i)?;
                cfg.data_listen = v
                    .parse()
                    .map_err(|e| format!("invalid --data-listen '{v}': {e}"))?;
            }
            "--discovery-port" => {
                let v = next(&mut i)?;
                let port: u16 = v
                    .parse()
                    .map_err(|e| format!("invalid --discovery-port '{v}': {e}"))?;
                cfg.discovery_listen = SocketAddr::new(cfg.api_listen.ip(), port);
            }
            "--data-dir" => cfg.data_dir = PathBuf::from(next(&mut i)?),
            "--web-dir" => cfg.web_dir = Some(PathBuf::from(next(&mut i)?)),
            "--sys-root" => {
                let root = PathBuf::from(next(&mut i)?);
                cfg.probe_cfg.sys_root = root;
            }
            "--mountinfo" => cfg.probe_cfg.mountinfo_path = PathBuf::from(next(&mut i)?),
            "--swaps" => cfg.probe_cfg.swaps_path = Some(PathBuf::from(next(&mut i)?)),
            "--no-swaps" => cfg.probe_cfg.swaps_path = None,
            "--server-name" => cfg.default_server_name = next(&mut i)?,
            "--backend" => {
                let v = next(&mut i)?;
                cfg.backend_mode = BackendMode::parse(&v)
                    .ok_or_else(|| format!("invalid --backend '{v}' (expected sim|kernel)"))?;
            }
            other => return Err(format!("unknown server option '{other}'")),
        }
        i += 1;
    }
    Ok(cfg)
}

fn parse_client_args(args: &[String]) -> Result<ClientDaemonConfig, String> {
    let mut cfg = ClientDaemonConfig::default();
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let next = |idx: &mut usize| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag {
            "--listen" => {
                let v = next(&mut i)?;
                cfg.listen = v
                    .parse()
                    .map_err(|e| format!("invalid --listen '{v}': {e}"))?;
            }
            "--data-dir" => cfg.data_dir = PathBuf::from(next(&mut i)?),
            "--web-dir" => cfg.web_dir = Some(PathBuf::from(next(&mut i)?)),
            "--client-name" => cfg.client_name = next(&mut i)?,
            "--discovery-port" => {
                let v = next(&mut i)?;
                let port: u16 = v
                    .parse()
                    .map_err(|e| format!("invalid --discovery-port '{v}': {e}"))?;
                cfg.discovery_ports = vec![port];
            }
            "--backend" => {
                let v = next(&mut i)?;
                cfg.backend_mode = ClientBackendMode::parse(&v).ok_or_else(|| {
                    format!("invalid --backend '{v}' (expected sim|linux-vhci|windows-usbip2)")
                })?;
            }
            other => return Err(format!("unknown clientd option '{other}'")),
        }
        i += 1;
    }
    Ok(cfg)
}

fn run_server_cmd(raw_args: &[std::ffi::OsString]) -> std::process::ExitCode {
    let args: Result<Vec<String>, _> = raw_args
        .iter()
        .map(|s| {
            s.clone()
                .into_string()
                .map_err(|_| "non-UTF8 argument".to_owned())
        })
        .collect();
    let cfg = match args.and_then(|a| parse_server_args(&a)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("server config error: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("tokio runtime failed: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };

    rt.block_on(async move {
        match start_server(cfg).await {
            Ok(running) => {
                eprintln!(
                    "rapiusb-server listening: api=http://{} data={} discovery={}/udp admin_token_file={} pairing_code_file={}",
                    running.api_addr,
                    running.data_addr,
                    running.discovery_addr,
                    running.secrets.admin_token_file.display(),
                    running.secrets.pairing_code_file.display(),
                );
                let _ = tokio::signal::ctrl_c().await;
                running.abort_all();
                std::process::ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("rapiusb-server failed: {e}");
                std::process::ExitCode::FAILURE
            }
        }
    })
}

fn run_clientd_cmd(raw_args: &[std::ffi::OsString]) -> std::process::ExitCode {
    let args: Result<Vec<String>, _> = raw_args
        .iter()
        .map(|s| {
            s.clone()
                .into_string()
                .map_err(|_| "non-UTF8 argument".to_owned())
        })
        .collect();
    let cfg = match args.and_then(|a| parse_client_args(&a)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("clientd config error: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("tokio runtime failed: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };

    rt.block_on(async move {
        match start_client_daemon(cfg).await {
            Ok(running) => {
                eprintln!(
                    "rapiusb-clientd listening: desktop_ui=http://{}/desktop",
                    running.listen_addr
                );
                let _ = tokio::signal::ctrl_c().await;
                running.service.disconnect_all().await;
                running.abort();
                std::process::ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("rapiusb-clientd failed: {e}");
                std::process::ExitCode::FAILURE
            }
        }
    })
}

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|cmd| cmd == "server") {
        return run_server_cmd(&args[1..]);
    }
    if args.first().is_some_and(|cmd| cmd == "clientd") {
        return run_clientd_cmd(&args[1..]);
    }

    let id = match args.as_slice() {
        [d, l] if d == "device" && l == "list" => None,
        [d, i, id]
            if d == "device" && i == "inspect" && id.to_str().is_some_and(is_valid_bus_id) =>
        {
            id.to_str()
        }
        _ => {
            print_usage();
            return std::process::ExitCode::FAILURE;
        }
    };

    match scan_with_config(&SysfsProbeConfig::default(), id) {
        Ok(rows) => {
            println!("{rows}");
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            match &error {
                ProbeError::NotFound => eprintln!("USB device not found"),
                ProbeError::Lookup(e) => eprintln!("USB lookup failed: {e}"),
            }
            error.exit_code().into()
        }
    }
}
