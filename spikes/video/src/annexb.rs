//! Separa un flujo Annex B en access units (un fotograma por unidad).
//! En producción el bit de marcador RTP delimita los fotogramas; esto solo
//! sirve para alimentar el spike con un fichero .h264.

/// Devuelve (inicio_del_start_code, inicio_de_la_NAL) de cada NAL.
fn nal_starts(d: &[u8]) -> Vec<(usize, usize)> {
    let mut v = Vec::new();
    let mut i = 0;
    while i + 3 <= d.len() {
        if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            let sc = if i > 0 && d[i - 1] == 0 { i - 1 } else { i };
            v.push((sc, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    v
}

pub fn access_units(d: &[u8]) -> Vec<&[u8]> {
    let nals = nal_starts(d);
    let mut aus = Vec::new();
    let mut au_start: Option<usize> = None;
    let mut has_vcl = false;
    for &(sc, n) in &nals {
        let Some(&h) = d.get(n) else { break };
        let t = h & 0x1f;
        let vcl = t == 1 || t == 5;
        // first_mb_in_slice == 0 se codifica ue(v) como un bit '1'.
        let first_slice = vcl && d.get(n + 1).is_some_and(|b| b & 0x80 != 0);
        let nuevo = has_vcl && (matches!(t, 6..=9) || first_slice);
        if nuevo {
            if let Some(s) = au_start {
                aus.push(&d[s..sc]);
            }
            au_start = Some(sc);
            has_vcl = false;
        }
        if au_start.is_none() {
            au_start = Some(sc);
        }
        has_vcl |= vcl;
    }
    if let Some(s) = au_start {
        aus.push(&d[s..]);
    }
    aus
}
