mod alloc_counter;

use std::hint::black_box;

use dl_voice::rtcp::{self, Nack};

#[test]
fn requests_keyframe_without_allocating() {
    let mut compound = rtcp::receiver_report(7).to_vec();
    let nack = rtcp::nack(7, 9, &[Nack { pid: 20, blp: 3 }; 256]).unwrap();
    compound.extend_from_slice(&nack);
    let before = alloc_counter::calls();
    assert!(rtcp::requests_keyframe(black_box(&compound), 9));
    assert!(!rtcp::requests_keyframe(black_box(&compound), 8));
    assert_eq!(alloc_counter::calls() - before, 0);
}
