//! `uplink-agent smart-helper`: the Linux root helper for disk health.
//!
//! Reading SMART data needs access and capabilities that also allow writing
//! to every disk, so the agent, which talks to the network, does not get
//! them. systemd starts one instance per connection of
//! `arcane-uplink-smart.socket`, with the accepted socket as stdin and stdout.
//! The helper checks that the peer is the agent's account, reads nothing from
//! it, finds the disks itself and writes one line with their health.

#[cfg(test)]
mod shipped;

/// Runs one helper instance; returns the process exit status.
#[cfg(target_os = "linux")]
pub fn run_main() -> u8 {
    use uplink_collectors::resources::linux::smart::smartctl;

    crate::act_helper::init_logging();
    let end = crate::act_helper::linux::with_connection("smart", |gate, peer, socket| {
        linux::serve(gate, peer, socket, smartctl::read_disks)
    });
    match end.flatten() {
        Ok(()) => 0,
        Err(err) => {
            tracing::error!(err = %format!("{err:#}"), "disk health helper gave no answer");
            crate::act_helper::EXIT_REFUSED
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn run_main() -> u8 {
    eprintln!("uplink-agent: smart-helper is only available on Linux");
    crate::act_helper::EXIT_REFUSED
}

#[cfg(target_os = "linux")]
mod linux {
    use anyhow::{bail, Context};
    use tokio::io::AsyncWrite;
    use uplink_collectors::resources::linux::smart::smartctl::DiskReport;

    use crate::act_helper::auth::{PeerCred, PeerGate};
    use crate::act_helper::protocol::write_line;

    /// Answers one connection. Without an answer the agent asks again later.
    pub async fn serve(
        gate: PeerGate,
        peer: PeerCred,
        mut answer: impl AsyncWrite + Unpin,
        read_disks: impl FnOnce() -> std::io::Result<DiskReport>,
    ) -> anyhow::Result<()> {
        if !gate.admits(&peer) {
            bail!(
                "uid {} is not the agent account; nothing was read",
                peer.uid
            );
        }
        let disks = read_disks().context("reading disk health")?;
        write_line(&mut answer, &disks)
            .await
            .context("answering the agent")?;
        tracing::info!(disks = disks.len(), "disk health reported");
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixStream;
        use uplink_collectors::resources::linux::smart::smartctl::DiskHealth;

        use super::*;

        const AGENT: u32 = 998;

        fn peer(uid: u32) -> PeerCred {
            PeerCred { uid, pid: Some(1) }
        }

        fn disks() -> std::io::Result<DiskReport> {
            Ok([("sda".to_owned(), DiskHealth::Passed)].into())
        }

        #[tokio::test]
        async fn another_account_gets_nothing_and_no_disk_is_read() {
            for uid in [0, 1000] {
                let mut answer = Vec::new();
                let end = serve(PeerGate::new(AGENT), peer(uid), &mut answer, || {
                    panic!("a disk was read for uid {uid}")
                });
                assert!(end.await.is_err());
                assert!(answer.is_empty());
            }
        }

        #[tokio::test]
        async fn what_the_peer_sends_changes_nothing() {
            for sent in ["", "{\"disk\":\"/dev/sdb\"}\n", "-d test /dev/mem"] {
                let (mut agent, helper) = UnixStream::pair().unwrap();
                agent.write_all(sent.as_bytes()).await.unwrap();
                serve(PeerGate::new(AGENT), peer(AGENT), helper, disks)
                    .await
                    .unwrap();
                let mut answer = [0; 64];
                let len = agent.read(&mut answer).await.unwrap();
                assert_eq!(&answer[..len], b"{\"sda\":\"Passed\"}\n", "{sent}");
            }
        }

        #[tokio::test]
        async fn a_failed_check_sends_nothing() {
            let mut answer = Vec::new();
            let end = serve(PeerGate::new(AGENT), peer(AGENT), &mut answer, || {
                Err(std::io::ErrorKind::NotFound.into())
            });
            assert!(end.await.is_err());
            assert!(answer.is_empty());
        }
    }
}
