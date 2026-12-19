//! Offline test tool: runs a recorded signal through the IntelliPan modulation stage.
//!
//!     cargo run --release -p audio-engine --example fxrender -- IN.f32 OUT.f32 MOD_RATE MOD_DEPTH
//!
//! IN is raw little-endian f32 mono at 48 kHz; the same signal goes into both channels. OUT is
//! raw little-endian f32, stereo, interleaved. `target/claude/simcmp.py` uses it to compare the
//! stage with captures of VoiceMeeter's own pad.

use audio_engine::dsp::intellipan::IntelliFx;
use audio_engine::dsp::util::pole_coeff;
use audio_types::{ENGINE_BLOCK_FRAMES as N, Intellipan, MAX_CHANNELS};
use std::fs;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        eprintln!("usage: fxrender IN.f32 OUT.f32 MOD_RATE MOD_DEPTH");
        std::process::exit(2);
    }
    let raw = fs::read(&args[1]).expect("cannot read the input file");
    let input: Vec<f32> = raw
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    let fx = Intellipan {
        mod_rate: args[3].parse().expect("MOD_RATE"),
        mod_depth: args[4].parse().expect("MOD_DEPTH"),
        ..Intellipan::NEUTRAL
    };

    let mut stage = IntelliFx::new();
    stage.set(fx);
    stage.reset();
    let k = pole_coeff(5.0, N as f32);
    let mut out = Vec::with_capacity(input.len() * 8);
    for chunk in input.chunks(N) {
        let mut buf = [[0.0_f32; N]; MAX_CHANNELS];
        for row in buf.iter_mut().take(2) {
            row[..chunk.len()].copy_from_slice(chunk);
        }
        stage.process(&mut buf, 2, chunk.len(), k);
        for i in 0..chunk.len() {
            out.extend_from_slice(&buf[0][i].to_le_bytes());
            out.extend_from_slice(&buf[1][i].to_le_bytes());
        }
    }
    fs::write(&args[2], out).expect("cannot write the output file");
}
