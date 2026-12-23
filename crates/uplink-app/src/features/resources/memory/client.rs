//! What one refresh of the Memory tab asks the agent.

use iced::futures::future::join;
use uplink_proto::resources::{
    Command, MemoryBreakdown, ProcessSort, ProcessStats, ReadCommand, Response, MAX_PROCESS_LIMIT,
    PILLAR,
};

use crate::features::resources::live::client::{Failure, ResourcesClient};

/// One answer of the agent.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub processes: Vec<ProcessStats>,
    pub breakdown: MemoryBreakdown,
}

/// A service that predates the breakdown rejects the unknown command as a bad request, which
/// reaches the app as a plain failure; the process list answered, so it is the service that is
/// too old.
pub fn breakdown_failure(failure: Failure) -> Failure {
    match failure {
        Failure::Failed(_) => Failure::Unsupported {
            feature: "the memory breakdown",
        },
        other => other,
    }
}

pub async fn fetch(client: ResourcesClient) -> Result<Loaded, Failure> {
    let processes = client.call(Command::Read(ReadCommand::Processes {
        sort: ProcessSort::Memory,
        limit: MAX_PROCESS_LIMIT,
    }));
    let breakdown = client.call(Command::Read(ReadCommand::MemoryBreakdown));
    let (processes, breakdown) = join(processes, breakdown).await;
    let processes = match processes? {
        Response::Processes(processes) => processes,
        other => return Err(Failure::unexpected(PILLAR, &other)),
    };
    let breakdown = match breakdown.map_err(breakdown_failure)? {
        Response::MemoryBreakdown(breakdown) => breakdown,
        other => return Err(Failure::unexpected(PILLAR, &other)),
    };
    Ok(Loaded {
        processes,
        breakdown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_request_asks_for_a_service_update() {
        let failure = breakdown_failure(Failure::Failed("bad request".into()));
        assert!(failure.is_unavailable());
        assert!(failure.message().contains("Update the service"));
    }

    #[test]
    fn other_failures_keep_their_meaning() {
        assert_eq!(breakdown_failure(Failure::Denied), Failure::Denied);
        assert_eq!(
            breakdown_failure(Failure::NotConnected),
            Failure::NotConnected
        );
    }
}
