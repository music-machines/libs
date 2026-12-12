//! A tiny SoundFont made in memory, so tests of SoundFont playback need no file.

/// Frames per cycle of the pitched samples: 441 Hz at 44.1 kHz.
const PERIOD: usize = 100;
const RATE: u32 = 44_100;

fn name(s: &str) -> [u8; 20] {
    let mut out = [0; 20];
    let n = s.len().min(19);
    out[..n].copy_from_slice(&s.as_bytes()[..n]);
    out
}

fn chunk(id: &[u8; 4], mut body: Vec<u8>) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.append(&mut body);
    if !out.len().is_multiple_of(2) {
        out.push(0);
    }
    out
}

fn list(kind: &[u8; 4], chunks: Vec<Vec<u8>>) -> Vec<u8> {
    let mut body = kind.to_vec();
    body.extend(chunks.into_iter().flatten());
    chunk(b"LIST", body)
}

fn words(values: &[u16]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A SoundFont with three presets: bank 0 program 0 `Sine`, bank 0 program 1
/// `Square`, and the drum kit (bank 128 program 0) `Noise Kit`. The pitched
/// ones loop, with key 69 at about 441 Hz; the kit is a short noise burst.
pub fn tiny() -> Vec<u8> {
    let sine: Vec<i16> = (0..PERIOD * 20)
        .map(|i| {
            let phase = (i % PERIOD) as f32 / PERIOD as f32;
            ((phase * std::f32::consts::TAU).sin() * 16_000.0) as i16
        })
        .collect();
    let square: Vec<i16> = (0..PERIOD * 20)
        .map(|i| {
            if i % PERIOD < PERIOD / 2 {
                16_000
            } else {
                -16_000
            }
        })
        .collect();
    let mut seed = 0x1234_5678u32;
    let noise: Vec<i16> = (0..RATE as usize / 5)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 18) as i16 - 8_192
        })
        .collect();

    // (name, bank, program, samples, looped)
    let presets = [
        ("Sine", 0u16, 0u16, sine, true),
        ("Square", 0, 1, square, true),
        ("Noise Kit", 128, 0, noise, false),
    ];

    let mut smpl = Vec::new();
    let (mut phdr, mut inst, mut shdr) = (Vec::new(), Vec::new(), Vec::new());
    let (mut pbag, mut pgen, mut ibag, mut igen) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut at = 0u32;
    for (i, (title, bank, program, data, looped)) in presets.iter().enumerate() {
        let i = i as u16;
        let len = data.len() as u32;

        phdr.extend(name(title));
        phdr.extend(words(&[*program, *bank, i]));
        phdr.extend([0; 12]);
        pbag.extend(words(&[i, 0]));
        pgen.extend(words(&[41, i])); // instrument

        inst.extend(name(title));
        inst.extend(words(&[i]));
        ibag.extend(words(&[i * 3, 0]));
        // releaseVolEnv of about 0.1 s, sampleModes, then sampleID (last).
        igen.extend(words(&[38, -4_000i16 as u16]));
        igen.extend(words(&[54, u16::from(*looped)]));
        igen.extend(words(&[53, i]));

        shdr.extend(name(title));
        for v in [at, at + len, at, at + len, RATE] {
            shdr.extend(v.to_le_bytes());
        }
        shdr.extend([69, 0]); // original key, correction
        shdr.extend(words(&[0, 1])); // link, mono

        smpl.extend(data.iter().flat_map(|s| s.to_le_bytes()));
        smpl.extend([0; 92]); // the 46 silent frames the format asks for
        at += len + 46;
    }

    let n = presets.len() as u16;
    phdr.extend(name("EOP"));
    phdr.extend(words(&[0, 0, n]));
    phdr.extend([0; 12]);
    pbag.extend(words(&[n, 0]));
    pgen.extend(words(&[0, 0]));
    inst.extend(name("EOI"));
    inst.extend(words(&[n]));
    ibag.extend(words(&[n * 3, 0]));
    igen.extend(words(&[0, 0]));
    shdr.extend(name("EOS"));
    shdr.extend([0; 26]);

    let info = list(
        b"INFO",
        vec![
            chunk(b"ifil", words(&[2, 1])),
            chunk(b"isng", b"EMU8000\0".to_vec()),
            chunk(b"INAM", b"tiny\0\0".to_vec()),
        ],
    );
    let sdta = list(b"sdta", vec![chunk(b"smpl", smpl)]);
    let pdta = list(
        b"pdta",
        vec![
            chunk(b"phdr", phdr),
            chunk(b"pbag", pbag),
            chunk(b"pmod", vec![0; 10]),
            chunk(b"pgen", pgen),
            chunk(b"inst", inst),
            chunk(b"ibag", ibag),
            chunk(b"imod", vec![0; 10]),
            chunk(b"igen", igen),
            chunk(b"shdr", shdr),
        ],
    );
    let mut body = b"sfbk".to_vec();
    body.extend([info, sdta, pdta].into_iter().flatten());
    chunk(b"RIFF", body)
}
