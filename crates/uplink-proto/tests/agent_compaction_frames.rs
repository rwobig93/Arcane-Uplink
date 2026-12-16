//! Wire bytes of the `agent` pillar's database compaction messages. A change
//! to any of them is a wire change to review: an app and a service of the
//! same release must keep reading each other's frames.
#![allow(clippy::unwrap_used)]

use uplink_proto::agent::{
    Command, CompactionOutcome, CompactionPhase, CompactionProgress, CompactionRun,
    CompactionTrigger, CompactionView, ConfigureCommand, ReadCommand, Response,
};
use uplink_proto::codec::FrameCodec;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn view() -> CompactionView {
    CompactionView {
        file_bytes: Some(268_435_456),
        reclaims_free_space: false,
        running: Some(CompactionProgress {
            phase: CompactionPhase::Compacting,
            started_at_ms: 1_765_620_000_000,
        }),
        last: Some(CompactionRun {
            trigger: CompactionTrigger::Startup,
            finished_at_ms: 1_765_610_000_000,
            outcome: CompactionOutcome::LowDisk {
                needed_bytes: 536_870_912,
                available_bytes: Some(1_048_576),
            },
        }),
    }
}

/// Each message with the frame bytes this tree encodes it to.
fn frames() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    vec![
        (
            "read compaction",
            FrameCodec::encode(&Command::Read(ReadCommand::Compaction)).unwrap(),
            READ_COMPACTION,
        ),
        (
            "compact store",
            FrameCodec::encode(&Command::Configure(ConfigureCommand::CompactStore)).unwrap(),
            COMPACT_STORE,
        ),
        (
            "compaction reply",
            FrameCodec::encode(&Response::Compaction(view())).unwrap(),
            COMPACTION_REPLY,
        ),
        (
            "compacted outcome",
            FrameCodec::encode(&CompactionOutcome::Compacted {
                bytes_before: 3,
                bytes_after: 2,
                took_ms: 1,
            })
            .unwrap(),
            COMPACTED_OUTCOME,
        ),
    ]
}

const READ_COMPACTION: &str = "81a452656164aa436f6d70616374696f6e";
const COMPACT_STORE: &str = "81a9436f6e666967757265ac436f6d7061637453746f7265";
const COMPACTION_REPLY: &str = concat!(
    "81aa436f6d70616374696f6e84aa66696c655f6279746573ce10000000b37265636c61696d735f667265655f",
    "7370616365c2a772756e6e696e6782a57068617365aa436f6d70616374696e67ad737461727465645f61745f",
    "6d73cf0000019b17272500a46c61737483a774726967676572a753746172747570ae66696e69736865645f61",
    "745f6d73cf0000019b168e8e80a76f7574636f6d6581a74c6f774469736b82ac6e65656465645f6279746573",
    "ce20000000af617661696c61626c655f6279746573ce00100000",
);
const COMPACTED_OUTCOME: &str = concat!(
    "81a9436f6d70616374656483ac62797465735f6265666f726503ab62797465735f616674657202a7746f6f6b",
    "5f6d7301",
);

#[test]
fn reading_is_read_tier_and_compacting_is_configure_tier() {
    use uplink_core::tier::PermissionTier;
    use uplink_proto::envelope::Request;

    let read = Request::from_command(&Command::Read(ReadCommand::Compaction)).unwrap();
    assert_eq!(read.tier, PermissionTier::Read);
    let compact =
        Request::from_command(&Command::Configure(ConfigureCommand::CompactStore)).unwrap();
    assert_eq!(compact.tier, PermissionTier::Configure);
    assert_eq!(compact.pillar, uplink_proto::agent::PILLAR);
}

#[test]
fn compaction_frames_keep_their_bytes() {
    let changed: Vec<String> = frames()
        .into_iter()
        .filter(|(_, encoded, pinned)| hex(encoded) != *pinned)
        .map(|(name, encoded, _)| format!("{name}: {}", hex(&encoded)))
        .collect();
    assert!(
        changed.is_empty(),
        "changed frames:\n{}",
        changed.join("\n")
    );
}

#[test]
fn compaction_frames_decode_back() {
    let reply: Response =
        FrameCodec::decode(&FrameCodec::encode(&Response::Compaction(view())).unwrap()).unwrap();
    assert_eq!(reply, Response::Compaction(view()));
    for command in [
        Command::Read(ReadCommand::Compaction),
        Command::Configure(ConfigureCommand::CompactStore),
    ] {
        let decoded: Command = FrameCodec::decode(&FrameCodec::encode(&command).unwrap()).unwrap();
        assert_eq!(decoded, command);
    }
}

/// A view from a peer that sends fewer fields decodes with the missing ones
/// at their defaults: nothing running, nothing known.
#[test]
fn a_partial_compaction_view_decodes_with_defaults() {
    #[derive(serde::Serialize)]
    struct Partial {
        reclaims_free_space: bool,
    }
    let decoded: CompactionView = FrameCodec::decode(
        &FrameCodec::encode(&Partial {
            reclaims_free_space: true,
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        decoded,
        CompactionView {
            reclaims_free_space: true,
            ..CompactionView::default()
        }
    );
}
