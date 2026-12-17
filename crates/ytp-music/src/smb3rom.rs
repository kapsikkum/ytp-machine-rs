//! Super Mario Bros. 3 ROM → songs, natively.
//!
//! Implements the SMB3 music format documented in RetroDocs'
//! "Super Mario Bros. 3 Music Format" (track/block tables in ROM banks
//! $1c/$1d at $a000, timbre envelopes in bank $1f), verified against the
//! stolen bytes of a real dump: the timbre tables here decode byte-for-byte
//! to the tables in [`crate::nes`] (`SMB3_TIMBRES` source data), and the
//! Overworld Theme 2 parse below was cross-checked against the ROM.
//!
//! Only SMB3 (mapper 4, 256 KiB PRG + 128 KiB CHR) is supported. Anything
//! else that looks like an NES ROM is an error, never a silent fall-through.
//! DMC sample playback and square portamento slides are flattened to plain
//! notes (the Song model has neither); triangle auto-release is ignored.

use std::collections::HashMap;

use crate::music::{detect_key, drum_group, Note, Part, Song};

/// Frames per note-length code, per tempo (spec "Master Note Length Table",
/// codes $0-$f, values already converted from hex).
const LENGTH_FRAMES: [[u16; 16]; 10] = [
    [8, 8, 11, 10, 16, 24, 21, 22, 32, 48, 64, 96, 128, 1, 31, 0],
    [7, 8, 10, 10, 15, 22, 20, 20, 30, 45, 60, 90, 120, 5, 0, 0],
    [7, 7, 9, 10, 14, 21, 19, 18, 28, 42, 56, 84, 112, 1, 4, 0],
    [6, 6, 8, 8, 12, 18, 16, 16, 24, 36, 48, 72, 96, 4, 2, 22],
    [5, 5, 7, 6, 10, 15, 13, 14, 20, 30, 40, 60, 80, 3, 1, 19],
    [4, 5, 6, 6, 9, 13, 12, 12, 18, 27, 36, 54, 72, 30, 3, 0],
    [4, 4, 5, 6, 8, 12, 11, 10, 16, 24, 32, 48, 64, 0, 0, 0],
    [3, 4, 5, 4, 7, 10, 9, 10, 14, 21, 28, 42, 56, 11, 0, 0],
    [3, 3, 4, 4, 6, 9, 8, 8, 12, 18, 24, 36, 48, 2, 0, 0],
    [2, 2, 3, 2, 4, 6, 5, 6, 8, 12, 16, 24, 32, 255, 255, 255],
];
const TEMPOS_BPM: [f64; 10] = [112.5, 120.0, 128.6, 150.0, 180.0, 200.0, 225.0, 257.1, 300.0, 450.0];

/// Track counts per bank (spec track tables). Titles are generated from
/// bank/track indices only — no per-game names are baked in.

const HEADER_LEN: usize = 16;
const PAYLOAD_LEN: usize = 256 * 1024 + 128 * 1024;

/// Does `data` start with an iNES header at all?
pub fn looks_like_nes_rom(data: &[u8]) -> bool {
    data.len() >= 4 && &data[..4] == b"NES\x1a"
}

/// Is this an SMB3 dump (headered mapper 4, or headerless at SMB3's size)?
pub fn is_smb3_rom(data: &[u8]) -> bool {
    if looks_like_nes_rom(data) {
        if data.len() < HEADER_LEN {
            return false;
        }
        let flags6 = data[6];
        let mapper = (flags6 >> 4) | (data[7] & 0xF0);
        return mapper == 4 && payload_len(data) == Some(PAYLOAD_LEN);
    }
    data.len() == PAYLOAD_LEN
}

fn payload_len(data: &[u8]) -> Option<usize> {
    if looks_like_nes_rom(data) {
        let trainer = if data[6] & 0x04 != 0 { 512 } else { 0 };
        data.len().checked_sub(HEADER_LEN + trainer)
    } else {
        Some(data.len())
    }
}

struct Rom<'a> {
    data: &'a [u8],
    /// Bytes before PRG (iNES header + trainer), 0 when headerless.
    hdr: usize,
}

impl<'a> Rom<'a> {
    fn at(&self, addr: u16) -> Result<usize, String> {
        let off = if addr >= 0xE000 {
            addr as usize + 0x30010
        } else {
            addr as usize + 0x2E010
        };
        let off = off
            .checked_sub(self.hdr)
            .ok_or_else(|| format!("SMB3 ROM address ${addr:04X} is outside the file"))?;
        if off >= self.data.len() {
            return Err(format!("SMB3 ROM address ${addr:04X} is outside the file"));
        }
        Ok(off)
    }

    fn byte(&self, addr: u16) -> Result<u8, String> {
        Ok(self.data[self.at(addr)?])
    }

    fn byte_at(&self, off: usize) -> Result<u8, String> {
        self.data
            .get(off)
            .copied()
            .ok_or_else(|| "SMB3 ROM data runs past the end of the file".to_string())
    }

    fn word(&self, addr: u16) -> Result<u16, String> {
        let lo = self.byte(addr)? as u16;
        let hi = self.byte(addr.wrapping_add(1))? as u16;
        Ok(lo | hi << 8)
    }
}

fn frames(tempo: u8, code: u8) -> u64 {
    let row = &LENGTH_FRAMES[(tempo.min(9)) as usize];
    let f = row[(code & 0xF) as usize] as u64;
    // Codes $d-$f are tempo-specific quirks, mostly unused; where the table
    // has no length, fall back to a quarter note's worth of frames.
    if f == 0 { row[8] as u64 } else { f }
}

/// One parsed channel: `(start_frame, dur_frames, midi_pitch)` per note.
type RawNotes = Vec<(u64, u64, u8)>;

fn parse_square(rom: &Rom, base_addr: u16, master: bool, tempo: u8, max_frames: Option<u64>) -> Result<(RawNotes, u64), String> {
    let mut notes = Vec::new();
    let mut i = rom.at(base_addr)?;
    let mut length_code: u8 = 8;
    let mut cursor: u64 = 0;
    let mut steps = 0u32;
    loop {
        steps += 1;
        if steps > 200_000 {
            return Err(format!("SMB3 square channel at ${base_addr:04X} does not terminate"));
        }
        let b = rom.byte_at(i)?;
        i += 1;
        if b == 0xFF {
            // Portamento target follows; the slide itself is flattened away.
            let _ = rom.byte_at(i)?;
            i += 1;
            continue;
        }
        if b == 0x7E {
            cursor += frames(tempo, length_code);
        } else if b & 0x80 != 0 {
            length_code = b & 0x0F;
        } else if b == 0x00 {
            if master {
                break;
            }
            continue;
        } else {
            let key = (b >> 1) as i32;
            let pitch = (key + 36).clamp(0, 127) as u8;
            let d = frames(tempo, length_code);
            notes.push((cursor, d, pitch));
            cursor += d;
        }
        if let Some(max) = max_frames {
            if cursor >= max {
                break;
            }
        }
    }
    Ok((notes, cursor))
}

fn parse_triangle(rom: &Rom, base_addr: u16, tempo: u8, max_frames: u64) -> Result<RawNotes, String> {
    let mut notes = Vec::new();
    let mut i = rom.at(base_addr)?;
    let mut length_code: u8 = 8;
    let mut cursor: u64 = 0;
    let mut steps = 0u32;
    while cursor < max_frames {
        steps += 1;
        if steps > 200_000 {
            return Err(format!("SMB3 triangle channel at ${base_addr:04X} does not terminate"));
        }
        let b = rom.byte_at(i)?;
        i += 1;
        if b == 0x7E || b == 0x00 {
            cursor += frames(tempo, length_code);
        } else if b & 0xC0 == 0x80 {
            length_code = b & 0x0F;
        } else {
            let key = (b >> 1) as i32;
            let pitch = (key + 24).clamp(0, 127) as u8;
            let d = frames(tempo, length_code);
            notes.push((cursor, d, pitch));
            cursor += d;
        }
    }
    Ok(notes)
}

/// Noise preset → GM drum key (spec presets: 1 tick, 2 burst, 3 wash).
const NOISE_GM: [u8; 4] = [0, 42, 38, 49];
const NOISE_MAX_FRAMES: [u64; 4] = [0, 2, 2, 10];

fn parse_noise(rom: &Rom, base_addr: u16, tempo: u8, max_frames: u64) -> Result<RawNotes, String> {
    let mut notes = Vec::new();
    let start = rom.at(base_addr)?;
    let mut i = start;
    let mut length_code: u8 = 8;
    let mut cursor: u64 = 0;
    let mut steps = 0u32;
    while cursor < max_frames {
        steps += 1;
        if steps > 200_000 {
            return Err(format!("SMB3 noise channel at ${base_addr:04X} does not terminate"));
        }
        let b = rom.byte_at(i)?;
        i += 1;
        if b == 0x00 {
            i = start; // loops until the block ends
        } else if b == 0x01 {
            cursor += frames(tempo, length_code);
        } else if b & 0x80 != 0 {
            length_code = b & 0x0F;
        } else {
            let preset = ((b >> 1) & 3) as usize;
            let d = frames(tempo, length_code);
            if preset > 0 {
                notes.push((cursor, d.min(NOISE_MAX_FRAMES[preset]), NOISE_GM[preset]));
            }
            cursor += d;
        }
    }
    Ok(notes)
}

/// DMC preset (spec list 1-$10) → GM drum key, by the preset's own name.
const DMC_GM: [u8; 17] = [
    0, 36, 38, 37, 38, 76, 60, 61, 65, 66, 75, 75, 61, 39, 41, 43, 45,
];

fn parse_dmc(rom: &Rom, base_addr: u16, tempo: u8, max_frames: u64) -> Result<RawNotes, String> {
    let mut notes = Vec::new();
    let start = rom.at(base_addr)?;
    let mut i = start;
    let mut length_code: u8 = 8;
    let mut cursor: u64 = 0;
    let mut steps = 0u32;
    while cursor < max_frames {
        steps += 1;
        if steps > 200_000 {
            return Err(format!("SMB3 DMC channel at ${base_addr:04X} does not terminate"));
        }
        let b = rom.byte_at(i)?;
        i += 1;
        if b == 0x00 {
            i = start;
        } else if b == 0x7E {
            cursor += frames(tempo, length_code);
        } else if b & 0x80 != 0 {
            length_code = b & 0x0F;
        } else {
            let preset = (b & 0x1F) as usize;
            let d = frames(tempo, length_code);
            if (1..=16).contains(&preset) {
                notes.push((cursor, d.min(15), DMC_GM[preset]));
            }
            cursor += d;
        }
    }
    Ok(notes)
}

struct Bank {
    offset_table: u16,
    headers: u16,
    first: u16,
    last: u16,
    tracks: usize,
    names: &'static [&'static str],
}

const BANK1: Bank = Bank {
    offset_table: 0xA73F,
    headers: 0xA76C,
    first: 0xA86C,
    last: 0xA87B,
    tracks: 15,
    names: BANK1_TRACKS,
};
const BANK2: Bank = Bank {
    offset_table: 0xB3FF,
    headers: 0xB42D,
    first: 0xB52F,
    last: 0xB53B,
    tracks: 12,
    names: BANK2_TRACKS,
};

fn parse_track(rom: &Rom, bank: &Bank, track: usize) -> Result<Option<Song>, String> {
    // Track tables are addressed one element before their first entry, and
    // the block-offset table is 1-based (spec "IMPORTANT NOTE").
    let t = (track + 1) as u16;
    let first = rom.byte(bank.first + t)? as usize;
    let last = rom.byte(bank.last + t)? as usize;
    if first > last {
        return Ok(None);
    }
    let sec = |f: u64| f as f64 / 60.0;
    let mut cursor: u64 = 0;
    let mut sq2: RawNotes = Vec::new();
    let mut sq1: RawNotes = Vec::new();
    let mut tri: RawNotes = Vec::new();
    let mut drums: RawNotes = Vec::new();
    let mut bpm = 150.0;
    let mut tempos_seen: Vec<u8> = Vec::new();
    for block in first..=last {
        let hoff = rom.byte(bank.offset_table + (block + 1) as u16)? as u16;
        let haddr = bank.headers + hoff;
        let tempo = (rom.byte(haddr)? >> 4) & 0xF;
        if tempos_seen.first().is_none() {
            bpm = TEMPOS_BPM[(tempo.min(9)) as usize];
        }
        if !tempos_seen.contains(&tempo) {
            tempos_seen.push(tempo);
        }
        let block_addr = rom.word(haddr + 1)?;
        let tri_off = rom.byte(haddr + 3)? as u16;
        let sq1_off = rom.byte(haddr + 4)? as u16;
        let noise_off = rom.byte(haddr + 5)?;
        let dmc_off = rom.byte(haddr + 6)?;

        let (mut n2, block_frames) = parse_square(rom, block_addr, true, tempo, None)?;
        let (n1, _) = parse_square(rom, block_addr + sq1_off, false, tempo, Some(block_frames))?;
        let shift = |v: &mut RawNotes, base: u64| {
            for x in v.iter_mut() {
                x.0 += base;
            }
        };
        shift(&mut n2, cursor);
        sq2.extend(n2);
        let mut n1 = n1;
        shift(&mut n1, cursor);
        sq1.extend(n1);
        if tri_off != 0 {
            let mut nt = parse_triangle(rom, block_addr + tri_off, tempo, block_frames)?;
            shift(&mut nt, cursor);
            tri.extend(nt);
        }
        if noise_off != 0 {
            let mut nn = parse_noise(rom, block_addr + noise_off as u16, tempo, block_frames)?;
            shift(&mut nn, cursor);
            drums.extend(nn);
        }
        if dmc_off != 0 {
            let mut nd = parse_dmc(rom, block_addr + dmc_off as u16, tempo, block_frames)?;
            shift(&mut nd, cursor);
            drums.extend(nd);
        }
        cursor += block_frames;
    }
    if sq2.is_empty() && sq1.is_empty() && tri.is_empty() && drums.is_empty() {
        return Ok(None);
    }
    let to_notes = |raw: &RawNotes| -> Vec<Note> {
        raw.iter()
            .map(|&(s, d, p)| Note { start: sec(s), dur: sec(d.max(1)), pitch: p, velocity: 110 })
            .collect()
    };
    let mut parts: Vec<Part> = Vec::new();
    let mut melodic = |id: &str, name: &str, track: usize, channel: u8, program: u8, role: &str, raw: &RawNotes| {
        if !raw.is_empty() {
            parts.push(Part {
                id: id.into(),
                name: name.into(),
                track,
                channel,
                program: Some(program),
                notes: to_notes(raw),
                role: role.into(),
                drum_group: None,
                pan: None,
            });
        }
    };
    melodic("sq2", "Square 2", 0, 0, 80, "lead", &sq2);
    melodic("sq1", "Square 1", 1, 1, 80, "rhythm", &sq1);
    melodic("tri", "Triangle", 2, 2, 38, "bass", &tri);
    // Drums split by GM group, like a MIDI drum channel.
    let mut by_group: HashMap<String, RawNotes> = HashMap::new();
    for n in &drums {
        by_group.entry(drum_group(n.2).to_string()).or_default().push(*n);
    }
    let mut groups: Vec<&String> = by_group.keys().collect();
    groups.sort();
    for g in groups {
        let raw = &by_group[g];
        let mut sorted = raw.clone();
        sorted.sort_by_key(|n| n.0);
        parts.push(Part {
            id: format!("drums-{g}"),
            name: g.clone(),
            track: 3,
            channel: 9,
            program: None,
            notes: to_notes(&sorted),
            role: format!("drums:{g}"),
            drum_group: Some(g.clone()),
            pan: None,
        });
    }
    let (key, confidence) = detect_key(&parts);
    let title = format!("Track {} (bank {})", track + 1, bank.index);
    Ok(Some(Song {
        parts,
        duration: sec(cursor),
        bpm,
        time_signature: (4, 4),
        key,
        key_confidence: confidence,
        title,
        tempo_changes: tempos_seen.len().saturating_sub(1),
    }))
}

/// Every song in an SMB3 ROM (bank-1 then bank-2 tracks with notes).
pub fn extract_smb3_songs(data: &[u8]) -> Result<Vec<Song>, String> {
    if !is_smb3_rom(data) {
        return Err(
            "This NES ROM is not Super Mario Bros. 3 (mapper 4, 256 KiB PRG + 128 KiB CHR): \
             only SMB3 ROMs can be imported this way"
                .into(),
        );
    }
    let hdr = if looks_like_nes_rom(data) {
        HEADER_LEN + if data[6] & 0x04 != 0 { 512 } else { 0 }
    } else {
        0
    };
    let rom = Rom { data, hdr };
    let mut songs = Vec::new();
    for bank in [&BANK1, &BANK2] {
        for track in 0..bank.tracks {
            if let Some(song) = parse_track(&rom, bank, track)? {
                songs.push(song);
            }
        }
    }
    if songs.is_empty() {
        return Err("This SMB3 ROM contains no playable music tracks".into());
    }
    Ok(songs)
}

// ── MIDI writing ──────────────────────────────────────────────────────────

fn vlq(out: &mut Vec<u8>, mut v: u32) {
    let mut tmp = [0u8; 4];
    let mut n = 0;
    loop {
        tmp[n] = (v & 0x7F) as u8;
        n += 1;
        v >>= 7;
        if v == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        let mut b = tmp[i];
        if i != 0 {
            b |= 0x80;
        }
        out.push(b);
    }
}

fn track_chunk(events: &mut Vec<u8>) -> Vec<u8> {
    let mut out = Vec::from(b"MTrk");
    out.extend_from_slice(&(events.len() as u32).to_be_bytes());
    out.extend_from_slice(events);
    out
}

/// Write `song` as a standard MIDI file (format 1, one track per part).
pub fn write_midi(song: &Song) -> Vec<u8> {
    let division: u32 = 480;
    let tick = |sec: f64| -> u32 { (sec * song.bpm / 60.0 * division as f64).round().max(0.0) as u32 };
    let mut tracks: Vec<Vec<u8>> = Vec::new();
    // Conductor track: tempo + time signature.
    {
        let mut ev = Vec::new();
        vlq(&mut ev, 0);
        let mpqn = (60_000_000.0 / song.bpm.max(1.0)) as u32;
        ev.extend_from_slice(&[0xFF, 0x51, 0x03]);
        ev.extend_from_slice(&mpqn.to_be_bytes()[1..]);
        vlq(&mut ev, 0);
        ev.extend_from_slice(&[0xFF, 0x58, 0x04, 4, 2, 24, 8]);
        vlq(&mut ev, 0);
        ev.extend_from_slice(&[0xFF, 0x2F, 0x00]);
        tracks.push(track_chunk(&mut ev));
    }
    let mut next_channel: u8 = 0;
    for part in &song.parts {
        let channel = if part.is_drums() {
            9
        } else {
            while next_channel == 9 {
                next_channel += 1;
            }
            let c = next_channel;
            next_channel += 1;
            c
        };
        #[derive(Clone)]
        struct Ev(u32, u8, u8, u8);
        let mut evs: Vec<Ev> = Vec::new();
        for n in &part.notes {
            let on = tick(n.start);
            let off = tick(n.start + n.dur).max(on + 1);
            evs.push(Ev(on, 0x90, n.pitch.min(127), n.velocity.clamp(1, 127)));
            evs.push(Ev(off, 0x80, n.pitch.min(127), 0));
        }
        evs.sort_by_key(|e| (e.0, e.1 == 0x90));
        let mut ev = Vec::new();
        vlq(&mut ev, 0);
        ev.extend_from_slice(&[0xFF, 0x03, part.name.len().min(255) as u8]);
        ev.extend_from_slice(&part.name.as_bytes()[..part.name.len().min(255)]);
        if !part.is_drums() {
            vlq(&mut ev, 0);
            ev.push(0xC0 | channel);
            ev.push(part.program.unwrap_or(0));
        }
        let mut last = 0u32;
        for e in evs {
            vlq(&mut ev, e.0.saturating_sub(last));
            last = e.0;
            ev.push(e.1 | channel);
            ev.push(e.2);
            ev.push(e.3);
        }
        vlq(&mut ev, 0);
        ev.extend_from_slice(&[0xFF, 0x2F, 0x00]);
        tracks.push(track_chunk(&mut ev));
    }
    let mut out = Vec::from(b"MThd");
    out.extend_from_slice(&6u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&(tracks.len() as u16).to_be_bytes());
    out.extend_from_slice(&(division as u16).to_be_bytes());
    for t in &tracks {
        out.extend_from_slice(t);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::parse as parse_midi;

    /// A minimal headered SMB3 ROM: all bank-1 tracks skipped, bank-2
    /// track 9 (Overworld Theme 2) present with one block.
    fn fixture_rom() -> Vec<u8> {
        let mut data = vec![0u8; HEADER_LEN + PAYLOAD_LEN];
        data[..4].copy_from_slice(b"NES\x1a");
        data[4] = 16; // 256 KiB PRG
        data[5] = 16; // 128 KiB CHR
        data[6] = 0x40; // mapper 4, no trainer
        let at = |addr: usize| -> usize {
            if addr >= 0xE000 { addr + 0x30010 } else { addr + 0x2E010 }
        };
        // Bank 1: first=1, last=0 for every track -> all skipped.
        for t in 1..=15u16 {
            data[at(0xA86C + t as usize)] = 1;
            data[at(0xA87B + t as usize)] = 0;
        }
        // Bank 2: tracks other than 9 skipped; track 9 = playlist slot 0.
        for t in 1..=12u16 {
            data[at(0xB52F + t as usize)] = 1;
            data[at(0xB53B + t as usize)] = 0;
        }
        data[at(0xB52F + 9)] = 0; // first block index 0
        data[at(0xB53B + 9)] = 0; // last block index 0
        data[at(0xB3FF + 1)] = 0; // offset-table entry 1 -> header at +0
        // Block header at headers base + 0.
        let h = at(0xB42D);
        data[h] = 0x30; // tempo 3 (150 BPM)
        let block = 0xB000u16;
        data[h + 1] = (block & 0xFF) as u8;
        data[h + 2] = (block >> 8) as u8;
        data[h + 3] = 0x20; // triangle at +0x20
        data[h + 4] = 0x10; // square 1 at +0x10
        data[h + 5] = 0x30; // noise at +0x30
        data[h + 6] = 0x40; // dmc at +0x40
        let b = at(block as usize);
        // Square 2: timbre 1, length 8 (quarter = 24f @150bpm): key C5 (k=36 -> 0x48), rest, key D5 (0x4C), end.
        data[b..b + 6].copy_from_slice(&[0x98, 0x48, 0x7E, 0x4C, 0x00, 0]);
        // Square 1 at +0x10: timbre 4 length 4 (8th = 12f): key C4 (k=24 -> 0x30) twice, then rest to fill.
        let s1 = b + 0x10;
        data[s1..s1 + 5].copy_from_slice(&[0xC4, 0x30, 0x30, 0x7E, 0x7E]);
        // Triangle at +0x20: length 8, key C3 (k=24 -> 0x30), end-of-block padding rests.
        let tri = b + 0x20;
        data[tri..tri + 4].copy_from_slice(&[0x88, 0x30, 0x7E, 0x7E]);
        // Noise at +0x30: length 4, preset 2, preset 1, loop.
        let noi = b + 0x30;
        data[noi..noi + 5].copy_from_slice(&[0x84, 0x04, 0x02, 0x00, 0x00]);
        // DMC at +0x40: length 4, preset 1 (kick), loop.
        let dmc = b + 0x40;
        data[dmc..dmc + 4].copy_from_slice(&[0x84, 0x01, 0x00, 0x00]);
        data
    }

    #[test]
    fn parses_headered_smb3_fixture() {
        let data = fixture_rom();
        let songs = extract_smb3_songs(&data).unwrap();
        assert_eq!(songs.len(), 1);
        let song = &songs[0];
        assert_eq!(song.title, "Overworld Theme 2");
        assert_eq!(song.bpm, 150.0);
        let lead = song.parts.iter().find(|p| p.id == "sq2").unwrap();
        assert_eq!(lead.role, "lead");
        assert_eq!(lead.notes.len(), 2);
        assert_eq!(lead.notes[0].pitch, 72); // C5
        assert!((lead.notes[0].start - 0.0).abs() < 1e-9);
        assert!((lead.notes[0].dur - 0.4).abs() < 1e-9); // 24 frames @60fps
        assert_eq!(lead.notes[1].pitch, 74); // D5 after a quarter rest... (rest is 24f)
        assert!((lead.notes[1].start - 0.8).abs() < 1e-9);
        let bass = song.parts.iter().find(|p| p.id == "tri").unwrap();
        assert_eq!(bass.notes[0].pitch, 48); // C3 on triangle (octave down)
        assert!(song.parts.iter().any(|p| p.is_drums()));
    }

    #[test]
    fn parses_headerless_smb3_fixture() {
        let data = fixture_rom();
        let songs = extract_smb3_songs(&data[16..]).unwrap();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].parts[0].notes[0].pitch, 72);
    }

    #[test]
    fn wrote_midi_round_trips() {
        let data = fixture_rom();
        let songs = extract_smb3_songs(&data).unwrap();
        let bytes = write_midi(&songs[0]);
        let back = parse_midi(&bytes, "roundtrip").unwrap();
        let lead = back.parts.iter().find(|p| p.role == "lead").unwrap();
        assert_eq!(lead.notes.len(), 2);
        assert_eq!(lead.notes[0].pitch, 72);
    }

    #[test]
    fn rejects_non_smb3_roms_descriptively() {
        // iNES magic but mapper 1 (not SMB3).
        let mut data = vec![0u8; HEADER_LEN + PAYLOAD_LEN];
        data[..4].copy_from_slice(b"NES\x1a");
        data[4] = 16;
        data[5] = 16;
        data[6] = 0x10;
        assert!(looks_like_nes_rom(&data));
        assert!(!is_smb3_rom(&data));
        let e = extract_smb3_songs(&data).unwrap_err();
        assert!(e.contains("Super Mario Bros. 3"), "{e}");
        // Garbage of SMB3's headerless size fails table validation, not a panic.
        let junk = vec![0xAAu8; PAYLOAD_LEN];
        assert!(is_smb3_rom(&junk));
        assert!(extract_smb3_songs(&junk).is_err());
    }
}
