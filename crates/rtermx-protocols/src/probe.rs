use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use rtermx_core::{ConnectionConfig, ConnectionProfile, ProtocolError};
use rtermx_terminal::resolve_shell;

/// Result of validating and probing a [`ConnectionProfile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    pub reachable: bool,
    pub endpoint: String,
    pub latency_ms: Option<u64>,
    pub detail: String,
}

/// Performs configuration validation plus a real local check or TCP reachability probe.
pub fn probe_connection(
    profile: &ConnectionProfile,
    timeout: Duration,
) -> Result<ProbeReport, ProtocolError> {
    profile
        .validate()
        .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?;

    let endpoint = profile.endpoint_summary();
    match &profile.config {
        ConnectionConfig::LocalTerminal(cfg) => {
            if let Some(dir) = &cfg.working_dir
                && !dir.is_dir()
            {
                return Ok(ProbeReport {
                    reachable: false,
                    endpoint,
                    latency_ms: Some(0),
                    detail: format!("Working directory not found: {}", dir.display()),
                });
            }
            let shell = resolve_shell(cfg);
            Ok(ProbeReport {
                reachable: true,
                endpoint,
                latency_ms: Some(0),
                detail: format!("Local PTY ready (shell: {shell})"),
            })
        }
        _ => {
            let (host, port) = profile.config.tcp_target().ok_or_else(|| {
                ProtocolError::InvalidConfig(format!(
                    "unable to determine TCP target for '{endpoint}'"
                ))
            })?;
            let start = Instant::now();
            let addrs: Vec<_> = (host.as_str(), port)
                .to_socket_addrs()
                .map_err(|err| {
                    ProtocolError::Io(format!("DNS resolution failed for {host}:{port}: {err}"))
                })?
                .collect();

            if addrs.is_empty() {
                return Ok(ProbeReport {
                    reachable: false,
                    endpoint,
                    latency_ms: None,
                    detail: format!("No addresses resolved for {host}:{port}"),
                });
            }

            let mut last_err = None;
            for addr in addrs {
                match TcpStream::connect_timeout(&addr, timeout) {
                    Ok(stream) => {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        let elapsed = start.elapsed().as_millis() as u64;
                        return Ok(ProbeReport {
                            reachable: true,
                            endpoint,
                            latency_ms: Some(elapsed),
                            detail: format!("TCP reachable at {addr} ({elapsed} ms)"),
                        });
                    }
                    Err(err) => {
                        last_err = Some(err);
                    }
                }
            }

            let elapsed = start.elapsed().as_millis() as u64;
            let reason = last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "connection failed".to_string());
            Ok(ProbeReport {
                reachable: false,
                endpoint,
                latency_ms: Some(elapsed),
                detail: format!("TCP probe failed for {host}:{port}: {reason}"),
            })
        }
    }
}
