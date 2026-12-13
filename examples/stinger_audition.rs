//! Render all built-in music stingers to separate WAV files.
//!
//! Run with:
//! cargo run --release --no-default-features --example stinger_audition
//! cargo run --release --no-default-features --example stinger_audition -- ./stingers 1234
use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use verdandi::prelude::{Engine, Layer, MusicConfig, MusicShared, MusicStinger};

const SAMPLE_RATE: u32 = 44_100;
const CHANNELS: u16 = 2;
const BITS_PER_SAMPLE: u16 = 16;
const DURATION_SECONDS: u32 = 5;
const FRAMES_PER_CHUNK: usize = 2_048;
const DEFAULT_OUTPUT: &str = "target/stinger-audition-pack";

fn main() {
    if let Err(error) = run() {
        eprintln!("stinger_audition: {error}");
        eprintln!("Usage: stinger_audition [output-directory] [seed]");
        std::process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let output = PathBuf::from(args.next().unwrap_or_else(|| DEFAULT_OUTPUT.to_owned()));
    let seed = args
        .next()
        .map(|value| value.parse::<u64>())
        .transpose()
        .map_err(|_| "seed must be an unsigned 64-bit integer")?
        .unwrap_or(0x5eed);
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    fs::create_dir_all(&output)?;

    for (stinger, name) in [
        (MusicStinger::CombatStart, "combat-start"),
        (MusicStinger::Victory, "victory"),
        (MusicStinger::BossReveal, "boss-reveal"),
        (MusicStinger::Transition, "transition"),
        (MusicStinger::Defeat, "defeat"),
        (MusicStinger::Retreat, "retreat"),
    ] {
        render_one(&output.join(format!("{name}.wav")), seed, stinger)?;
    }
    println!("Rendered six stingers to {}", output.display());
    Ok(())
}

fn render_one(path: &Path, seed: u64, stinger: MusicStinger) -> Result<(), Box<dyn Error>> {
    let config = MusicConfig {
        seed,
        layers_enabled: [false; Layer::COUNT],
        auto_intensity: false,
        ..MusicConfig::default()
    };
    let shared = Arc::new(MusicShared::new(&config));
    let mut engine = Engine::new(shared.clone(), &config);
    shared.request_stinger(stinger);

    let frames_total = u64::from(SAMPLE_RATE) * u64::from(DURATION_SECONDS);
    let data_bytes = frames_total * u64::from(CHANNELS) * u64::from(BITS_PER_SAMPLE / 8);
    let data_size = u32::try_from(data_bytes)?;
    let riff_size = u32::try_from(36u64 + data_bytes)?;
    let mut writer = BufWriter::new(File::create(path)?);
    writer.write_all(&wav_header(SAMPLE_RATE, data_size, riff_size))?;

    let mut samples = vec![0.0_f32; FRAMES_PER_CHUNK * usize::from(CHANNELS)];
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    let mut remaining = frames_total;
    while remaining > 0 {
        let frames = remaining.min(FRAMES_PER_CHUNK as u64) as usize;
        let count = frames * usize::from(CHANNELS);
        engine.render_interleaved(&mut samples[..count]);
        pcm.clear();
        for sample in &samples[..count] {
            let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
            pcm.extend_from_slice(&value.to_le_bytes());
        }
        writer.write_all(&pcm)?;
        remaining -= frames as u64;
    }
    writer.flush()?;
    println!("Rendered {stinger:?} to {}", path.display());
    Ok(())
}

fn wav_header(sample_rate: u32, data_size: u32, riff_size: u32) -> [u8; 44] {
    let mut header = [0_u8; 44];
    let byte_rate = sample_rate * u32::from(CHANNELS) * u32::from(BITS_PER_SAMPLE) / 8;
    let block_align = CHANNELS * BITS_PER_SAMPLE / 8;
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&riff_size.to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16_u32.to_le_bytes());
    header[20..22].copy_from_slice(&1_u16.to_le_bytes());
    header[22..24].copy_from_slice(&CHANNELS.to_le_bytes());
    header[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    header[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    header[32..34].copy_from_slice(&block_align.to_le_bytes());
    header[34..36].copy_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_size.to_le_bytes());
    header
}
