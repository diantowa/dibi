//! "Over SSH": a local port forwarded to the database through a jump host, using the system `ssh`.
//!
//! No SSH library is linked (that would add a few MB to a tool whose point is to be small); the OpenSSH
//! client that every developer machine already has does the work. It runs without a terminal, so it can only
//! authenticate with a key or an agent, never ask for a password.

use std::io::Read as _;
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::Ssh;

pub struct Tunnel {
    child: Child,
    /// The local port the database is reachable on.
    pub local_port: u16,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The arguments for `ssh`, as a list so nothing is ever passed through a shell.
pub fn args(ssh: &Ssh, local_port: u16, remote_host: &str, remote_port: u16) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "-N".into(),
        "-T".into(),
        "-L".into(),
        format!("127.0.0.1:{local_port}:{remote_host}:{remote_port}"),
        "-o".into(),
        "ExitOnForwardFailure=yes".into(),
        "-o".into(),
        // No terminal: fail instead of asking for a password or a host key confirmation.
        "BatchMode=yes".into(),
        "-o".into(),
        // A first connection to a new host is accepted and remembered; a changed key is refused.
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        "ServerAliveInterval=30".into(),
        "-p".into(),
        ssh.port.to_string(),
    ];
    if !ssh.key_file.trim().is_empty() {
        a.push("-i".into());
        a.push(ssh.key_file.trim().to_string());
        a.push("-o".into());
        a.push("IdentitiesOnly=yes".into());
    }
    let target = if ssh.user.trim().is_empty() {
        ssh.host.trim().to_string()
    } else {
        format!("{}@{}", ssh.user.trim(), ssh.host.trim())
    };
    // A host that starts with '-' would be read as an option.
    a.push("--".into());
    a.push(target);
    a
}

/// A free local port: bind to 0, read the port, release it.
fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// Starts the tunnel and waits until the local port accepts connections (or ssh gives up).
pub fn open(
    ssh: &Ssh,
    remote_host: &str,
    remote_port: u16,
    timeout: Duration,
) -> Result<Tunnel, String> {
    if ssh.host.trim().is_empty() {
        return Err("the SSH host is empty".into());
    }
    let local_port = free_port().map_err(|e| format!("no free local port: {e}"))?;
    let mut child = Command::new("ssh")
        .args(args(ssh, local_port, remote_host, remote_port))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                "the `ssh` command was not found; install an OpenSSH client".to_string()
            }
            _ => format!("could not start ssh: {e}"),
        })?;

    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            let reason = stderr.trim();
            return Err(format!(
                "ssh to {} ended ({status}){}",
                ssh.host.trim(),
                if reason.is_empty() {
                    String::new()
                } else {
                    format!(": {reason}")
                }
            ));
        }
        if TcpStream::connect_timeout(
            &([127, 0, 0, 1], local_port).into(),
            Duration::from_millis(200),
        )
        .is_ok()
        {
            return Ok(Tunnel { child, local_port });
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "ssh to {} did not open the tunnel within {} s",
                ssh.host.trim(),
                timeout.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh(user: &str, key: &str) -> Ssh {
        Ssh {
            host: "bastion.example.com".into(),
            port: 2222,
            user: user.into(),
            key_file: key.into(),
        }
    }

    #[test]
    fn the_command_forwards_a_local_port_and_never_prompts() {
        let a = args(&ssh("me", ""), 50001, "db.internal", 5432);
        assert!(
            a.windows(2)
                .any(|w| w == ["-L", "127.0.0.1:50001:db.internal:5432"])
        );
        assert!(a.contains(&"BatchMode=yes".to_string()));
        assert!(a.contains(&"ExitOnForwardFailure=yes".to_string()));
        assert!(a.windows(2).any(|w| w == ["-p", "2222"]));
        assert_eq!(a.last().unwrap(), "me@bastion.example.com");
        assert!(!a.contains(&"-i".to_string()));
    }

    #[test]
    fn a_key_file_is_used_alone() {
        let a = args(&ssh("me", " /home/me/.ssh/id_ed25519 "), 1, "h", 1);
        assert!(
            a.windows(2)
                .any(|w| w == ["-i", "/home/me/.ssh/id_ed25519"])
        );
        assert!(a.contains(&"IdentitiesOnly=yes".to_string()));
    }

    #[test]
    fn the_target_cannot_be_read_as_an_option() {
        let a = args(&ssh("", ""), 1, "h", 1);
        let dashes = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(dashes, a.len() - 2, "the target follows `--`");
        let mut evil = ssh("", "");
        evil.host = "-oProxyCommand=touch /tmp/x".into();
        let a = args(&evil, 1, "h", 1);
        assert_eq!(a[a.len() - 2], "--");
    }

    #[test]
    fn an_empty_host_is_refused_before_anything_starts() {
        let mut s = ssh("me", "");
        s.host = "  ".into();
        assert!(open(&s, "h", 1, Duration::from_millis(10)).is_err());
    }

    // ---- end to end, against a real sshd -------------------------------------------------------------------
    //
    // Needs an sshd on 127.0.0.1:2222 accepting the key /tmp/sshtest/id_test, and CrateDB on port 5433.
    // `DIBI_SSH_TEST=1` turns them on; without it they are skipped. See docs/connections.md.

    fn live() -> bool {
        std::env::var_os("DIBI_SSH_TEST").is_some()
    }

    fn local_sshd(key: &str) -> Ssh {
        Ssh {
            host: "127.0.0.1".into(),
            port: 2222,
            user: "root".into(),
            key_file: key.into(),
        }
    }

    #[test]
    fn a_tunnel_reaches_the_database_and_closes_with_its_owner() {
        if !live() {
            return;
        }
        let tunnel = open(
            &local_sshd("/tmp/sshtest/id_test"),
            "127.0.0.1",
            5433,
            Duration::from_secs(15),
        )
        .expect("tunnel opens");
        let port = tunnel.local_port;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let profile = dibi_db::Profile {
                host: "127.0.0.1".into(),
                port,
                user: "crate".into(),
                database: "doc".into(),
                ssl: dibi_db::SslMode::Disable,
                ..Default::default()
            };
            let conn = dibi_db::Connection::connect(&profile)
                .await
                .expect("connect through the tunnel");
            let r = conn.execute("SELECT 41 + 1", 1).await.unwrap();
            assert_eq!(r.rows[0][0].as_deref(), Some("42"));
        });
        drop(tunnel);
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300))
                .is_err(),
            "the local port must close when the tunnel is dropped"
        );
    }

    #[test]
    fn a_wrong_key_and_a_dead_host_say_what_went_wrong() {
        if !live() {
            return;
        }
        // A key the server does not know: ssh fails with its own message.
        let other = std::env::temp_dir().join("dibi_unknown_key");
        let _ = std::fs::remove_file(&other);
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&other)
            .status()
            .unwrap();
        assert!(made.success());
        let err = open(
            &local_sshd(other.to_str().unwrap()),
            "127.0.0.1",
            5433,
            Duration::from_secs(15),
        )
        .err()
        .expect("must fail");
        assert!(
            err.contains("Permission denied") || err.contains("publickey"),
            "{err}"
        );

        // Nothing listening on the ssh port.
        let mut dead = local_sshd("/tmp/sshtest/id_test");
        dead.port = 1;
        let err = open(&dead, "127.0.0.1", 5433, Duration::from_secs(15))
            .err()
            .expect("must fail");
        assert!(err.contains("ssh to 127.0.0.1 ended"), "{err}");
        let _ = std::fs::remove_file(&other);
        let _ = std::fs::remove_file(other.with_extension("pub"));
    }
}
