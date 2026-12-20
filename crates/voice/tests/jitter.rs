use dl_voice::jitter::{JitterBuffer, Playout};

fn take_seq(jitter: &mut JitterBuffer) -> u16 {
    let Some(Playout::Frame { seq, .. }) = jitter.pop() else {
        panic!("se esperaba una trama");
    };
    seq
}

#[test]
fn jitter_reorders() {
    let mut j = JitterBuffer::new();
    assert!(j.pop().is_none());
    j.push(22, 1920, b"c");
    j.push(20, 0, b"a");
    j.push(21, 960, b"b");
    assert_eq!(take_seq(&mut j), 20);
    assert!(matches!(
        j.pop(),
        Some(Playout::Frame {
            seq: 21,
            ts: 960,
            payload: b"b"
        })
    ));
    assert_eq!(take_seq(&mut j), 22);
    assert!(j.pop().is_none());
}

#[test]
fn jitter_drops_late() {
    let mut j = JitterBuffer::new();
    j.push(3, 0, &[1]);
    assert_eq!(take_seq(&mut j), 3);
    assert!(j.pop().is_none());
    j.push(5, 1920, &[3]);
    assert!(matches!(j.pop(), Some(Playout::Lost { next: Some([3]) })));
    assert!(!j.push(4, 960, &[2]));
    assert_eq!(take_seq(&mut j), 5);
    assert!(!j.push(3, 0, &[1]));
    assert!(j.pop().is_none());
}

#[test]
fn jitter_peek_only_exposes_the_immediate_successor() {
    let mut j = JitterBuffer::new();
    assert!(j.push(65_533, 0, b"a"));
    assert!(j.push(0, 2880, b"d"));
    assert_eq!(j.peek(), Some(&b"a"[..]));
    assert_eq!(take_seq(&mut j), 65_533);
    assert!(matches!(j.pop(), Some(Playout::Lost { next: None })));
    assert!(j.peek().is_none());
    assert!(matches!(j.pop(), Some(Playout::Lost { next: Some(b"d") })));
    assert_eq!(j.peek(), Some(&b"d"[..]));
    assert_eq!(take_seq(&mut j), 0);
    assert!(j.peek().is_none());
}

#[test]
fn jitter_resyncs_after_sender_restart() {
    let mut j = JitterBuffer::new();
    assert!(j.push(500, 480_000, b"antes"));
    assert!(j.push(501, 480_960, b"pendiente"));
    assert_eq!(take_seq(&mut j), 500);
    assert!(!j.push(0, 0, b"a"));
    assert!(!j.push(1, 960, b"b"));
    assert!(j.push(2, 1920, b"c"));
    assert!(j.push(3, 2880, b"d"));
    assert_eq!(take_seq(&mut j), 2);
    assert_eq!(take_seq(&mut j), 3);
    assert!(j.pop().is_none());
}

#[test]
fn jitter_keeps_playout_for_near_or_interrupted_late_packets() {
    let mut j = JitterBuffer::new();
    assert!(j.push(500, 480_000, b"antes"));
    assert_eq!(take_seq(&mut j), 500);
    for seq in [398, 399, 400, 401, 402, 1, 2] {
        assert!(!j.push(seq, u32::from(seq) * 960, b"tarde"));
    }
    assert!(j.push(501, 480_960, b"nuevo"));
    assert!(!j.push(3, 2880, b"tarde"));
    assert_eq!(take_seq(&mut j), 501);
    assert!(j.pop().is_none());
}

#[test]
fn jitter_does_not_resync_on_duplicates_or_across_a_short_wrap() {
    let mut j = JitterBuffer::new();
    assert!(j.push(10, 1_000_000, b"antes"));
    assert_eq!(take_seq(&mut j), 10);
    for seq in [60_000, 60_000, 60_000, 65_533, 65_534, 65_535] {
        assert!(!j.push(seq, 0, b"tarde"));
    }
    assert!(j.push(11, 1_000_960, b"nuevo"));
    assert_eq!(take_seq(&mut j), 11);
}

#[test]
fn jitter_cap_10() {
    let mut j = JitterBuffer::new();
    for i in 0..14 {
        j.push(i, u32::from(i) * 960, &[1; 1500]);
    }
    for i in 4..14 {
        assert_eq!(take_seq(&mut j), i);
    }
    assert!(j.pop().is_none());
    // Una discontinuidad larga no debe producir segundos de PLC.
    j.push(900, 864_000, &[2]);
    assert_eq!(take_seq(&mut j), 900);
}

#[test]
fn jitter_drops_duplicates() {
    let mut j = JitterBuffer::new();
    assert!(j.push(42, 960, b"primero"));
    assert!(!j.push(42, 960, b"repetido"));
    assert!(!j.push(42, 1920, b"conflicto"));
    assert!(matches!(
        j.pop(),
        Some(Playout::Frame {
            payload: b"primero",
            ..
        })
    ));
    assert!(!j.push(42, 960, b"repetido"));
    assert!(j.pop().is_none());
}

#[test]
fn jitter_seq_wrap() {
    let mut j = JitterBuffer::new();
    j.push(0, 0, b"c");
    j.push(65534, u32::MAX - 1919, b"a");
    j.push(65535, u32::MAX - 959, b"b");
    assert_eq!(take_seq(&mut j), 65534);
    assert_eq!(take_seq(&mut j), 65535);
    assert_eq!(take_seq(&mut j), 0);
    assert!(!j.push(65535, u32::MAX - 959, b"b"));
    assert!(j.push(1, 960, b"d"));
    assert_eq!(take_seq(&mut j), 1);
}

#[test]
fn jitter_rejects_bad_sizes_without_moving_playout() {
    let mut j = JitterBuffer::new();
    j.push(10, 0, &[1]);
    assert!(!j.push(200, 960, &[]));
    assert!(!j.push(201, 1920, &[0; 1501]));
    assert_eq!(take_seq(&mut j), 10);
    assert!(j.pop().is_none());
}

#[test]
fn jitter_rejects_replay_from_previous_sequence_cycle() {
    let mut j = JitterBuffer::new();
    for i in [7u32, 30_000, 60_000, 65_542] {
        assert!(j.push(i as u16, i * 960, b"voz"));
        assert_eq!(take_seq(&mut j), i as u16);
    }
    assert!(!j.push(7, 7 * 960, b"voz"));
    assert!(j.push(7, 65_543 * 960, b"nuevo"));
    assert!(matches!(
        j.pop(),
        Some(Playout::Frame {
            payload: b"nuevo",
            ..
        })
    ));
}

#[test]
fn jitter_rejects_backwards_timestamp_while_queued() {
    let mut j = JitterBuffer::new();
    assert!(j.push(10, 1000, &[1]));
    assert_eq!(take_seq(&mut j), 10);
    assert!(j.push(11, 1960, &[2]));
    assert!(!j.push(12, 1100, &[3]));
    assert!(j.push(13, 3880, &[4]));
    assert!(!j.push(12, 4000, &[3]));
    assert!(j.push(12, 2920, &[3]));
    for seq in 11..=13 {
        assert_eq!(take_seq(&mut j), seq);
    }
}
