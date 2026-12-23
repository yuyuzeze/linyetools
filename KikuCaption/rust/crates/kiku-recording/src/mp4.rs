//! A small, pure-Rust check of a finished MP4: walk the top-level boxes (skipping `mdat` by
//! seeking, so the media data is never read), then parse only `moov` for the movie header and each
//! track's handler and media header. Enough to tell a playable recording from a truncated one
//! without an external tool.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

/// `moov` is read into memory; anything larger than this is not a recording we wrote.
const MAX_MOOV_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mp4Info {
    pub has_ftyp: bool,
    pub has_moov: bool,
    pub has_video: bool,
    pub has_audio: bool,
    /// `mvhd` duration.
    pub movie_duration: Option<Duration>,
    /// `mdhd` duration of the first video track.
    pub video_duration: Option<Duration>,
    /// `mdhd` duration of the first audio track.
    pub audio_duration: Option<Duration>,
    pub size_bytes: u64,
}

impl Mp4Info {
    /// An MP4 a player can open: file type and movie boxes present, a video track, and a movie
    /// duration above zero.
    pub fn is_playable(&self) -> bool {
        self.size_bytes > 0
            && self.has_ftyp
            && self.has_moov
            && self.has_video
            && self.movie_duration.is_some_and(|d| !d.is_zero())
    }
}

/// Inspects the file at `path`. `None` when it cannot be opened or read.
pub fn inspect(path: &Path) -> Option<Mp4Info> {
    let file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    inspect_reader(&mut BufReader::new(file), len).ok()
}

/// Inspects `len` bytes from `r`, which is positioned anywhere (it is rewound).
pub fn inspect_reader<R: Read + Seek>(r: &mut R, len: u64) -> io::Result<Mp4Info> {
    let mut info = Mp4Info { size_bytes: len, ..Mp4Info::default() };
    let mut pos = 0u64;
    while pos + 8 <= len {
        r.seek(SeekFrom::Start(pos))?;
        let mut head = [0u8; 8];
        r.read_exact(&mut head)?;
        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let kind = [head[4], head[5], head[6], head[7]];
        let (size, header) = match size32 {
            0 => (len - pos, 8), // extends to the end of the file
            1 => {
                if pos + 16 > len {
                    break;
                }
                let mut large = [0u8; 8];
                r.read_exact(&mut large)?;
                (u64::from_be_bytes(large), 16)
            }
            n => (u64::from(n), 8),
        };
        if size < header || pos.checked_add(size).is_none_or(|end| end > len) {
            break; // malformed or truncated: whatever follows is unreadable
        }
        match &kind {
            b"ftyp" => info.has_ftyp = true,
            b"moov" => {
                let body_len = size - header;
                if body_len > MAX_MOOV_BYTES {
                    break;
                }
                let mut body = vec![0u8; body_len as usize];
                r.read_exact(&mut body)?;
                info.has_moov = true;
                parse_moov(&body, &mut info);
            }
            _ => {}
        }
        pos += size;
    }
    Ok(info)
}

/// Child boxes of an in-memory container body: `(type, body)`. Stops at the first malformed one.
fn children(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        if data.len() < 8 {
            return None;
        }
        let size32 = be_u32(data, 0)?;
        let kind = [data[4], data[5], data[6], data[7]];
        let (size, header) = match size32 {
            0 => (data.len() as u64, 8usize),
            1 => (be_u64(data, 8)?, 16usize),
            n => (u64::from(n), 8usize),
        };
        if size < header as u64 || size > data.len() as u64 {
            data = &[];
            return None;
        }
        let (this, rest) = data.split_at(size as usize);
        data = rest;
        Some((kind, &this[header..]))
    })
}

fn parse_moov(moov: &[u8], info: &mut Mp4Info) {
    for (kind, body) in children(moov) {
        match &kind {
            b"mvhd" => info.movie_duration = header_duration(body),
            b"trak" => {
                let Some(mdia) = children(body).find(|(k, _)| k == b"mdia").map(|(_, b)| b) else {
                    continue;
                };
                let mut handler = None;
                let mut duration = None;
                for (k, b) in children(mdia) {
                    match &k {
                        // version/flags (4), pre_defined (4), handler_type (4)
                        b"hdlr" if b.len() >= 12 => handler = Some([b[8], b[9], b[10], b[11]]),
                        b"mdhd" => duration = header_duration(b),
                        _ => {}
                    }
                }
                match handler.as_ref() {
                    Some(b"vide") if !info.has_video => {
                        info.has_video = true;
                        info.video_duration = duration;
                    }
                    Some(b"soun") if !info.has_audio => {
                        info.has_audio = true;
                        info.audio_duration = duration;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Timescale and duration of an `mvhd` / `mdhd` body (both share this layout). An all-ones
/// duration means "unknown" and gives `None`.
fn header_duration(b: &[u8]) -> Option<Duration> {
    let (timescale, duration): (u32, u64) = match *b.first()? {
        0 => (be_u32(b, 12)?, be_u32(b, 16).filter(|&d| d != u32::MAX)?.into()),
        1 => (be_u32(b, 20)?, be_u64(b, 24).filter(|&d| d != u64::MAX)?),
        _ => return None,
    };
    (timescale > 0).then(|| Duration::from_secs_f64(duration as f64 / f64::from(timescale)))
}

fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be_u64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn large_bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = 1u32.to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(&((body.len() + 16) as u64).to_be_bytes());
        v.extend_from_slice(body);
        v
    }

    /// `mvhd` / `mdhd` version 0 body (only the fields we read are meaningful).
    fn header_v0(timescale: u32, duration: u32) -> Vec<u8> {
        let mut b = vec![0u8; 4 + 4 + 4];
        b.extend_from_slice(&timescale.to_be_bytes());
        b.extend_from_slice(&duration.to_be_bytes());
        b.extend_from_slice(&[0u8; 80]);
        b
    }

    fn header_v1(timescale: u32, duration: u64) -> Vec<u8> {
        let mut b = vec![1u8, 0, 0, 0];
        b.extend_from_slice(&[0u8; 16]);
        b.extend_from_slice(&timescale.to_be_bytes());
        b.extend_from_slice(&duration.to_be_bytes());
        b.extend_from_slice(&[0u8; 80]);
        b
    }

    fn trak(handler: &[u8; 4], mdhd: Vec<u8>) -> Vec<u8> {
        let mut hdlr = vec![0u8; 8];
        hdlr.extend_from_slice(handler);
        hdlr.extend_from_slice(&[0u8; 13]);
        let mdia = [bx(b"mdhd", &mdhd), bx(b"hdlr", &hdlr)].concat();
        bx(b"trak", &[bx(b"tkhd", &[0u8; 84]), bx(b"mdia", &mdia)].concat())
    }

    fn moov(mvhd: Vec<u8>, traks: &[Vec<u8>]) -> Vec<u8> {
        let mut body = bx(b"mvhd", &mvhd);
        for t in traks {
            body.extend_from_slice(t);
        }
        bx(b"moov", &body)
    }

    fn ftyp() -> Vec<u8> {
        bx(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41")
    }

    fn check(file: &[u8]) -> Mp4Info {
        inspect_reader(&mut Cursor::new(file), file.len() as u64).unwrap()
    }

    #[test]
    fn faststart_recording_is_playable_with_track_durations() {
        let file = [
            ftyp(),
            moov(
                header_v0(1000, 3_000),
                &[trak(b"vide", header_v0(15_360, 46_080)), trak(b"soun", header_v0(16_000, 48_000))],
            ),
            bx(b"mdat", &[0xAB; 64]),
        ]
        .concat();
        let info = check(&file);
        assert!(info.is_playable(), "{info:?}");
        assert!(info.has_audio);
        assert_eq!(info.movie_duration, Some(Duration::from_secs(3)));
        assert_eq!(info.video_duration, Some(Duration::from_secs(3)));
        assert_eq!(info.audio_duration, Some(Duration::from_secs(3)));
    }

    #[test]
    fn moov_after_a_64_bit_mdat_and_version_1_headers() {
        let file = [
            ftyp(),
            large_bx(b"mdat", &[0u8; 32]),
            moov(header_v1(600, 1_200), &[trak(b"vide", header_v1(90_000, 180_000))]),
        ]
        .concat();
        let info = check(&file);
        assert!(info.is_playable(), "{info:?}");
        assert!(!info.has_audio);
        assert_eq!(info.movie_duration, Some(Duration::from_secs(2)));
        assert_eq!(info.video_duration, Some(Duration::from_secs(2)));
    }

    #[test]
    fn killed_recording_without_moov_is_not_playable() {
        // FFmpeg killed mid-write: an mdat whose size runs to (or past) the end, no moov.
        let truncated = [ftyp(), bx(b"mdat", &[0u8; 64])[..40].to_vec()].concat();
        let info = check(&truncated);
        assert!(info.has_ftyp && !info.has_moov && !info.is_playable(), "{info:?}");

        let mut to_eof = ftyp();
        to_eof.extend_from_slice(&0u32.to_be_bytes());
        to_eof.extend_from_slice(b"mdat");
        to_eof.extend_from_slice(&[0u8; 32]);
        assert!(!check(&to_eof).is_playable());
    }

    #[test]
    fn needs_a_video_track_and_a_duration() {
        let audio_only = [ftyp(), moov(header_v0(1000, 3_000), &[trak(b"soun", header_v0(16_000, 48_000))])].concat();
        let info = check(&audio_only);
        assert!(info.has_audio && !info.has_video && !info.is_playable());

        let zero = [ftyp(), moov(header_v0(1000, 0), &[trak(b"vide", header_v0(1000, 0))])].concat();
        assert!(!check(&zero).is_playable());

        let unknown = [ftyp(), moov(header_v0(1000, u32::MAX), &[trak(b"vide", header_v0(1000, 10))])].concat();
        assert_eq!(check(&unknown).movie_duration, None);

        let no_ftyp = moov(header_v0(1000, 3_000), &[trak(b"vide", header_v0(1000, 3_000))]);
        assert!(!check(&no_ftyp).is_playable());
    }

    #[test]
    fn garbage_and_empty_input() {
        assert!(!check(b"").is_playable());
        assert!(!check(b"not an mp4 file at all, just text").is_playable());
        // A box claiming a size smaller than its header.
        let bad = [4u32.to_be_bytes().to_vec(), b"ftyp".to_vec(), vec![0u8; 16]].concat();
        assert!(!check(&bad).has_ftyp);
    }

    #[test]
    fn inspects_a_file_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rec.mp4");
        let file = [ftyp(), moov(header_v0(1000, 500), &[trak(b"vide", header_v0(1000, 500))]), bx(b"mdat", &[1; 8])].concat();
        std::fs::write(&path, &file).unwrap();
        let info = inspect(&path).unwrap();
        assert!(info.is_playable());
        assert_eq!(info.size_bytes, file.len() as u64);
        assert!(inspect(&dir.path().join("missing.mp4")).is_none());
    }
}
