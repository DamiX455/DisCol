mod alloc_counter;

use std::hint::black_box;

use dl_voice::mixer::Mixer;

// Única prueba de este binario para aislar el contador del resto de la suite.
#[test]
fn mixer_no_alloc_per_frame() {
    let mut mixer = Mixer::new();
    let voice = [0.0625; 1920];
    let before = alloc_counter::calls();
    for _ in 0..100 {
        for _ in 0..10 {
            mixer.add(black_box(&voice), 1.0);
        }
        assert_eq!(black_box(mixer.take())[1919], 0.625);
    }
    assert_eq!(alloc_counter::calls() - before, 0);
}
