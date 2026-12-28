//! WAV reading and the checks a recording must pass before it reaches the engine.

use std::fmt;

pub const RATE: usize = 16_000;
pub const MAX_SECONDS: usize = 300;

/// A problem to show to the person, not a bug.
#[derive(Debug, Clone, PartialEq)]
pub struct UserError(pub String);

impl fmt::Display for UserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UserError {}

pub fn user<T>(message: impl Into<String>) -> Result<T, UserError> {
    Err(UserError(message.into()))
}

/// Samples of a 16-bit mono 16 kHz WAV file.
pub fn read_wav(data: &[u8]) -> Result<Vec<i16>, UserError> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return user("This is not a WAV file.");
    }
    let u16_at = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    let mut format_ok = None;
    let mut at = 12;
    while at + 8 <= data.len() {
        let body = at + 8;
        let size = u32_at(at + 4) as usize;
        let left = data.len() - body;
        match &data[at..at + 4] {
            b"fmt " if size >= 16 && size <= left => {
                format_ok = Some(
                    u16_at(body) == 1
                        && u16_at(body + 2) == 1
                        && u32_at(body + 4) as usize == RATE
                        && u16_at(body + 14) == 16,
                );
            }
            b"data" => {
                if format_ok != Some(true) {
                    return user("Audio must be 16-bit mono WAV at 16 kHz.");
                }
                let pcm = &data[body..body + size.min(left)];
                return Ok(pcm
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes([b[0], b[1]]))
                    .collect());
            }
            _ => {}
        }
        if size > left {
            break;
        }
        at = body + size + (size & 1);
    }
    user("This WAV file has no audio.")
}

/// Check a recording and return its length in seconds.
pub fn check_wav(data: &[u8]) -> Result<f64, UserError> {
    let pcm = read_wav(data)?;
    let seconds = pcm.len() as f64 / RATE as f64;
    if seconds < 1.0 {
        return user("The recording is shorter than one second.");
    }
    if seconds > MAX_SECONDS as f64 + 1.0 {
        return user(format!(
            "The recording is longer than {} minutes. Record it in parts.",
            MAX_SECONDS / 60
        ));
    }
    let loud = pcm
        .as_chunks::<{ RATE / 10 }>()
        .0
        .iter()
        .filter(|w| {
            let energy: f64 = w.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
            (energy / w.len() as f64).sqrt() > 100.0
        })
        .count();
    if loud < 3 {
        return user("No speech was heard. Check the microphone and record again.");
    }
    Ok(seconds)
}

/// Build a WAV file, for tests and the benchmark.
#[cfg(test)]
pub fn write_wav(pcm: &[i16], rate: u32) -> Vec<u8> {
    let bytes = pcm.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + bytes as usize);
    out.extend(b"RIFF");
    out.extend((36 + bytes).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(bytes.to_le_bytes());
    out.extend(pcm.iter().flat_map(|v| v.to_le_bytes()));
    out
}

#[cfg(test)]
pub fn tone(seconds: f64, amplitude: f64) -> Vec<u8> {
    let n = (seconds * RATE as f64) as usize;
    let pcm: Vec<i16> = (0..n)
        .map(|i| (amplitude * (i as f64 * 0.1).sin()) as i16)
        .collect();
    write_wav(&pcm, RATE as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_recordings() {
        assert_eq!(check_wav(&tone(3.0, 6000.0)), Ok(3.0));
        for bad in [
            vec![],
            b"RIFFxx".to_vec(),
            tone(0.5, 6000.0),
            tone(302.0, 6000.0),
            tone(3.0, 20.0),
            write_wav(&[1000; 48000], 8000),
        ] {
            assert!(check_wav(&bad).is_err());
        }
    }

    #[test]
    fn damaged_files_never_panic() {
        let good = tone(1.5, 6000.0);
        for n in 0..64 {
            let _ = read_wav(&good[..n]);
            for v in [0, 255] {
                let mut bad = good.clone();
                bad[n] = v;
                let _ = read_wav(&bad);
            }
        }
    }
}
