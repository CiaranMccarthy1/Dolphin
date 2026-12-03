use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, UnixStream};
use tokio::process::{Child, Command};
use tokio::task::{JoinHandle, JoinSet};

use crate::storage::{Profile, ssh_host};

pub(super) fn hostname(host: url::Host) -> String {
    match host {
        url::Host::Ipv6(ip) => ip.to_string(),
        host => host.to_string(),
    }
}

pub(super) struct Tunnel {
    child: Child,
    _directory: TempDir,
    log: JoinHandle<()>,
    forwarder: Option<JoinHandle<()>>,
    listener: Arc<TcpListener>,
    diagnostics: Arc<Mutex<Vec<u8>>>,
    pub port: u16,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        self.log.abort();
        if let Some(task) = &self.forwarder {
            task.abort();
        }
    }
}

impl Tunnel {
    pub async fn start(profile: &Profile) -> Result<Option<Self>> {
        let Some(settings) = &profile.ssh else {
            return Ok(None);
        };
        let jump_host = hostname(ssh_host(&settings.host)?);
        let destination = ssh_host(&profile.host)?;
        // A private SSH socket lets Dolphin keep the TCP port bound until the
        // session closes, even if OpenSSH exits before another driver connects.
        let directory = tempfile::Builder::new()
            .prefix("dolphin-ssh-")
            .tempdir_in("/tmp")?;
        let socket = directory.path().join("forward");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .context("Could not open a local SSH forwarding port")?;
        let port = listener.local_addr()?.port();
        let forward = format!("{}:{destination}:{}", socket.display(), profile.port);
        let timeout = Duration::from_secs(profile.timeout_seconds.into());

        let mut command = Command::new("ssh");
        command.args(["-F", "/dev/null", "-N", "-T"]).args([
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "UpdateHostKeys=no",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
            &format!("ConnectTimeout={}", profile.timeout_seconds),
            "-p",
            &settings.port.to_string(),
            "-l",
            settings.user.trim(),
            "-L",
            &forward,
        ]);
        if !settings.identity_file.is_empty() {
            command.args([
                "-i",
                &settings.identity_file.replace('%', "%%"),
                "-o",
                "IdentitiesOnly=yes",
            ]);
        }
        command
            .args(["--", &jump_host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().context("Could not start OpenSSH (ssh)")?;
        let mut stderr = child
            .stderr
            .take()
            .context("Could not capture OpenSSH diagnostics")?;
        let diagnostics = Arc::new(Mutex::new(Vec::new()));
        let log_buffer = Arc::clone(&diagnostics);
        let log = tokio::spawn(async move {
            let mut chunk = [0; 1024];
            while let Ok(count @ 1..) = stderr.read(&mut chunk).await {
                let mut buffer = log_buffer.lock().unwrap();
                let discard = (buffer.len() + count).saturating_sub(8192);
                buffer.drain(..discard);
                buffer.extend_from_slice(&chunk[..count]);
            }
        });
        let mut tunnel = Self {
            child,
            _directory: directory,
            log,
            forwarder: None,
            diagnostics,
            port,
            listener: Arc::new(listener),
        };

        let started = Instant::now();
        loop {
            if let Some(status) = tunnel
                .child
                .try_wait()
                .context("Could not check the SSH tunnel")?
            {
                let _ = (&mut tunnel.log).await;
                bail!(
                    "SSH tunnel to {jump_host} exited ({status}). {}",
                    tunnel.message()
                );
            }
            if socket.exists() {
                tunnel.forwarder = Some(tokio::spawn(forward_connections(
                    Arc::clone(&tunnel.listener),
                    socket,
                )));
                return Ok(Some(tunnel));
            }
            if started.elapsed() >= timeout {
                bail!(
                    "SSH tunnel to {jump_host} timed out after {} s. {}",
                    profile.timeout_seconds,
                    tunnel.message()
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub fn check(&mut self) -> Result<()> {
        if self
            .forwarder
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            bail!("The local SSH forward closed.");
        }
        if let Some(status) = self.child.try_wait()? {
            bail!("The SSH tunnel closed ({status}). {}", self.message());
        }
        Ok(())
    }

    fn message(&self) -> String {
        String::from_utf8_lossy(&self.diagnostics.lock().unwrap())
            .trim()
            .to_owned()
    }
}

async fn forward_connections(listener: Arc<TcpListener>, socket: PathBuf) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept(), if connections.len() < 16 => {
                match accepted {
                    Ok((mut tcp, _)) => {
                        let socket = socket.clone();
                        connections.spawn(async move {
                            if let Ok(mut ssh) = UnixStream::connect(socket).await {
                                let _ = tcp.set_nodelay(true);
                                let _ = tokio::io::copy_bidirectional(&mut tcp, &mut ssh).await;
                            }
                        });
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Could not accept a local SSH forwarding connection");
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::SshTunnel;

    #[tokio::test]
    #[ignore = "requires a trusted local OpenSSH fixture"]
    async fn detects_tunnel_loss_and_removes_private_socket() {
        let Ok(port) = std::env::var("DOLPHIN_SSH_TEST_PORT") else {
            eprintln!("Set DOLPHIN_SSH_TEST_PORT to run this test.");
            return;
        };
        let profile = Profile {
            host: "localhost".into(),
            port: 55432,
            ssh: Some(SshTunnel {
                host: "127.0.0.1".into(),
                port: port.parse().unwrap(),
                user: std::env::var("DOLPHIN_SSH_TEST_USER").unwrap(),
                identity_file: std::env::var("DOLPHIN_SSH_TEST_KEY").unwrap_or_default(),
            }),
            ..Profile::default()
        };
        let mut tunnel = Tunnel::start(&profile).await.unwrap().unwrap();
        let directory = tunnel._directory.path().to_owned();
        assert!(directory.join("forward").exists());
        tunnel.child.kill().await.unwrap();
        assert!(
            tunnel
                .check()
                .unwrap_err()
                .to_string()
                .contains("SSH tunnel closed")
        );
        assert!(
            TcpListener::bind((Ipv4Addr::LOCALHOST, tunnel.port))
                .await
                .is_err()
        );
        drop(tunnel);
        assert!(!directory.exists());
    }
}
