use dl_voice::{DaveEvent, ProposalOperation, VoiceAction, VoiceSession, protocol};
use serde_json::{Value, json};

const LIMIT: usize = 1024 * 1024;

fn session() -> VoiceSession {
    let mut s = VoiceSession::new(
        17,
        42,
        "sesion".to_owned().into(),
        "token".to_owned().into(),
        "a.discord.media",
    )
    .unwrap();
    s.on_text(r#"{"op":8,"d":{"heartbeat_interval":13750}}"#);
    s
}

fn sent(action: VoiceAction) -> Value {
    let VoiceAction::SendText(text) = action else {
        panic!("se esperaba SendText");
    };
    serde_json::from_str(&text).unwrap()
}

#[test]
fn speaking_and_membership() {
    let mut s = session();
    assert_eq!(
        s.on_text(r#"{"op":11,"d":{"user_ids":["42",7,"18446744073709551615"]}}"#),
        [VoiceAction::Dave(DaveEvent::ClientsConnect {
            user_ids: vec![42, 7, u64::MAX]
        })]
    );
    assert_eq!(
        s.on_text(r#"{"op":5,"d":{"user_id":"42","ssrc":18,"speaking":1}}"#),
        [VoiceAction::Speaking { user: 42, ssrc: 18 }]
    );
    assert_eq!(
        s.on_text(r#"{"op":13,"d":{"user_id":42}}"#),
        [VoiceAction::ClientDisconnect { user: 42 }]
    );
    for (active, flag) in [(true, 1), (false, 0)] {
        assert_eq!(
            sent(protocol::speaking(18, active)),
            json!({"op":5,"d":{"speaking":flag,"delay":0,"ssrc":18}})
        );
    }
}

#[test]
fn dave_transitions_and_epochs() {
    let mut s = session();
    for (frame, event) in [
        (
            r#"{"op":21,"d":{"transition_id":0,"protocol_version":1}}"#,
            DaveEvent::PrepareTransition {
                transition_id: 0,
                protocol_version: 1,
            },
        ),
        (
            r#"{"op":22,"d":{"transition_id":513}}"#,
            DaveEvent::ExecuteTransition { transition_id: 513 },
        ),
        (
            r#"{"op":24,"d":{"epoch":4294967296,"protocol_version":1,"extra":1}}"#,
            DaveEvent::PrepareEpoch {
                epoch: 4294967296,
                protocol_version: 1,
            },
        ),
    ] {
        assert_eq!(s.on_text(frame), [VoiceAction::Dave(event)]);
    }
    assert_eq!(
        sent(protocol::transition_ready(513)),
        json!({"op":23,"d":{"transition_id":513}})
    );
    assert_eq!(
        sent(protocol::invalid_commit_welcome(9)),
        json!({"op":31,"d":{"transition_id":9}})
    );
}

#[test]
fn binary_frame_parsing() {
    let mut s = session();
    for (frame, event) in [
        (
            &[0x12, 0x34, 25, 1, 2, 3][..],
            DaveEvent::ExternalSender(vec![1, 2, 3]),
        ),
        (
            &[0, 1, 27, 0, 2, 4, 6],
            DaveEvent::Proposals {
                operation: ProposalOperation::Append,
                proposals: vec![2, 4, 6],
            },
        ),
        (
            &[0, 2, 27, 1, 1, 8],
            DaveEvent::Proposals {
                operation: ProposalOperation::Revoke,
                proposals: vec![1, 8],
            },
        ),
        (
            &[0, 3, 29, 1, 2, 5],
            DaveEvent::AnnounceCommit {
                transition_id: 258,
                commit: vec![5],
            },
        ),
        (
            &[0, 4, 30, 0xab, 0xcd, 9, 7],
            DaveEvent::Welcome {
                transition_id: 43981,
                welcome: vec![9, 7],
            },
        ),
    ] {
        assert_eq!(s.on_binary(frame), [VoiceAction::Dave(event)]);
    }
}

#[test]
fn outbound_mls_has_opcode_without_sequence() {
    assert_eq!(
        protocol::key_package(&[5, 6]),
        Some(VoiceAction::SendBinary(vec![26, 5, 6]))
    );
    assert_eq!(
        protocol::commit_welcome(&[7, 8], None),
        Some(VoiceAction::SendBinary(vec![28, 7, 8]))
    );
    assert_eq!(
        protocol::commit_welcome(&[7], Some(&[8, 9])),
        Some(VoiceAction::SendBinary(vec![28, 7, 8, 9]))
    );
    assert!(protocol::key_package(&[]).is_none());
    assert!(protocol::commit_welcome(&[], Some(&[1])).is_none());
    assert!(protocol::commit_welcome(&[2], Some(&vec![3; LIMIT - 1])).is_none());
    assert!(protocol::key_package(&vec![4; LIMIT]).is_none());
}

#[test]
fn oversized_binary_rejected() {
    let mut s = session();
    let mut frame = vec![0; LIMIT + 1];
    frame[..3].copy_from_slice(&[0, 11, 25]);
    assert!(matches!(s.on_binary(&frame[..LIMIT]).as_slice(),
        [VoiceAction::Dave(DaveEvent::ExternalSender(data))] if data.len() == LIMIT-3));
    frame[1] = 12;
    assert!(s.on_binary(&frame).is_empty());
    assert_eq!(sent(s.on_heartbeat_due(10).remove(0))["d"]["seq_ack"], 11);
}

#[test]
fn oversized_text_rejected_before_parsing() {
    let mut s = session();
    let mut text = String::from(r#"{"op":13,"seq":37,"d":{"user_id":"77"}}"#);
    text.push_str(&" ".repeat(LIMIT - text.len()));
    assert_eq!(
        s.on_text(&text),
        [VoiceAction::ClientDisconnect { user: 77 }]
    );
    text.push(' ');
    assert!(s.on_text(&text).is_empty());
}

#[test]
fn malformed_or_wrong_direction_frames_are_ignored() {
    let mut s = session();
    for frame in [
        &[][..],
        &[1],
        &[0, 1],
        &[0, 1, 25],
        &[0, 1, 27],
        &[0, 1, 27, 0],
        &[0, 1, 27, 2, 1],
        &[0, 1, 29, 1],
        &[0, 1, 30, 1, 2],
        &[0, 1, 26, 5],
        &[0, 1, 28, 5],
        &[0, 1, 255, 5],
    ] {
        assert!(s.on_binary(frame).is_empty(), "{frame:?}");
    }
    for frame in [
        "{",
        "[]",
        r#"{"op":5,"d":{"user_id":"abc","ssrc":42}}"#,
        r#"{"op":13,"d":{"user_id":-1}}"#,
        r#"{"op":11,"d":{"user_ids":["1","?"]}}"#,
        r#"{"op":22,"d":{"transition_id":65536}}"#,
        r#"{"op":23,"d":{"transition_id":1}}"#,
        r#"{"op":24,"d":{"epoch":1}}"#,
        r#"{"op":31,"d":{"transition_id":1}}"#,
    ] {
        assert!(s.on_text(frame).is_empty(), "{frame}");
    }
    assert_eq!(
        s.on_text(r#"{"op":13,"d":{"user_id":99}}"#),
        [VoiceAction::ClientDisconnect { user: 99 }]
    );
}
