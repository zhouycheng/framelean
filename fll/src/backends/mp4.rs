//! Presentation information in complete progressive QuickTime/MP4 recordings.
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::Path,
};

struct Atom {
    kind: [u8; 4],
    start: u64,
    payload: Range<u64>,
}

fn invalid_atom() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "MP4 atom exceeds its parent")
}

fn next_atom(file: &mut File, remaining: &mut Range<u64>) -> io::Result<Option<Atom>> {
    if remaining.is_empty() {
        return Ok(None);
    }
    let start = remaining.start;
    let available = remaining.end - start;
    if available < 8 {
        return Err(invalid_atom());
    }
    file.seek(SeekFrom::Start(start))?;
    let mut header = [0; 8];
    file.read_exact(&mut header)?;
    let (size, header_size) = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
        0 => (available, 8),
        1 if available >= 16 => {
            let mut extended = [0; 8];
            file.read_exact(&mut extended)?;
            (u64::from_be_bytes(extended), 16)
        }
        size => (u64::from(size), 8),
    };
    if size < header_size || size > available {
        return Err(invalid_atom());
    }
    remaining.start = start + size;
    Ok(Some(Atom {
        start,
        kind: header[4..].try_into().unwrap(),
        payload: start + header_size..remaining.start,
    }))
}

fn find(file: &mut File, mut range: Range<u64>, kind: &[u8; 4]) -> io::Result<Option<Atom>> {
    while let Some(atom) = next_atom(file, &mut range)? {
        if &atom.kind == kind {
            return Ok(Some(atom));
        }
    }
    Ok(None)
}

fn field<const N: usize>(file: &mut File, atom: &Atom, offset: u64) -> io::Result<[u8; N]> {
    if atom.payload.end - atom.payload.start < offset + N as u64 {
        return Err(invalid_atom());
    }
    file.seek(SeekFrom::Start(atom.payload.start + offset))?;
    let mut value = [0; N];
    file.read_exact(&mut value)?;
    Ok(value)
}

#[derive(Default)]
struct RollGroups {
    description: Option<u64>,
    mapping: Option<u64>,
}

fn progressive_movie(file: &mut File) -> io::Result<Option<Atom>> {
    let size = file.metadata()?.len();
    let Some(movie) = find(file, 0..size, b"moov")? else {
        return Ok(None);
    };
    // Fragmented movies can carry timing and roll groups in individual fragments.
    Ok(find(file, movie.payload.clone(), b"mvex")?
        .is_none()
        .then_some(movie))
}

fn track(
    file: &mut File,
    movie: &Atom,
    handler_type: &[u8; 4],
) -> io::Result<Option<(Atom, Atom)>> {
    let mut tracks = movie.payload.clone();
    while let Some(track) = next_atom(file, &mut tracks)? {
        if track.kind != *b"trak" {
            continue;
        }
        let Some(media) = find(file, track.payload.clone(), b"mdia")? else {
            continue;
        };
        let Some(handler) = find(file, media.payload.clone(), b"hdlr")? else {
            continue;
        };
        if field(file, &handler, 8)? == *handler_type {
            return Ok(Some((track, media)));
        }
    }
    Ok(None)
}

fn audio_roll_groups(file: &mut File, movie: &Atom) -> io::Result<Option<RollGroups>> {
    if let Some((_, media)) = track(file, movie, b"soun")? {
        let Some(info) = find(file, media.payload, b"minf")? else {
            return Ok(None);
        };
        let Some(table) = find(file, info.payload, b"stbl")? else {
            return Ok(None);
        };
        let mut groups = RollGroups::default();
        let mut samples = table.payload;
        while let Some(atom) = next_atom(file, &mut samples)? {
            if matches!(&atom.kind, b"sgpd" | b"sbgp") && field(file, &atom, 4)? == *b"roll" {
                if atom.kind == *b"sgpd" {
                    groups.description = Some(atom.start);
                } else {
                    groups.mapping = Some(atom.start);
                }
            }
        }
        return Ok(Some(groups));
    }
    Ok(None)
}

fn child(file: &mut File, atom: &Atom, kind: &[u8; 4]) -> io::Result<Atom> {
    find(file, atom.payload.clone(), kind)?.ok_or_else(invalid_atom)
}

// Version 0 stores durations in 32 bits; version 1 uses 64 bits.
struct DurationField {
    position: u64,
    wide: bool,
    value: u64,
}

impl DurationField {
    fn read(file: &mut File, atom: &Atom, v0: u64, v1: u64) -> io::Result<Self> {
        let (wide, offset, value) = match field::<1>(file, atom, 0)?[0] {
            0 => (
                false,
                v0,
                u64::from(u32::from_be_bytes(field(file, atom, v0)?)),
            ),
            1 => (true, v1, u64::from_be_bytes(field(file, atom, v1)?)),
            _ => return Err(invalid_atom()),
        };
        Ok(Self {
            position: atom.payload.start + offset,
            wide,
            value,
        })
    }

    fn write(&self, file: &mut File, value: u64) -> io::Result<()> {
        file.seek(SeekFrom::Start(self.position))?;
        if self.wide {
            file.write_all(&value.to_be_bytes())
        } else {
            file.write_all(
                &u32::try_from(value)
                    .map_err(|_| invalid_atom())?
                    .to_be_bytes(),
            )
        }
    }
}

fn clock(file: &mut File, header: &Atom) -> io::Result<(u32, DurationField)> {
    let duration = DurationField::read(file, header, 16, 24)?;
    let scale = u32::from_be_bytes(field(file, header, if duration.wide { 20 } else { 12 })?);
    if scale == 0 {
        return Err(invalid_atom());
    }
    Ok((scale, duration))
}

fn simple_edit(file: &mut File, track: &Atom) -> io::Result<Option<(DurationField, u64)>> {
    let Some(edits) = find(file, track.payload.clone(), b"edts")? else {
        return Ok(None);
    };
    let list = child(file, &edits, b"elst")?;
    if u32::from_be_bytes(field(file, &list, 4)?) != 1 {
        return Ok(None);
    }
    let duration = DurationField::read(file, &list, 8, 8)?;
    let start = DurationField::read(file, &list, 12, 16)?;
    let rate = u32::from_be_bytes(field(file, &list, if duration.wide { 24 } else { 16 })?);
    let max_start = if start.wide {
        i64::MAX as u64
    } else {
        i32::MAX as u64
    };
    Ok((start.value <= max_start && rate == 0x10000).then_some((duration, start.value)))
}

struct VideoEdit {
    ticks: u64,
    scale: u32,
    holds_last_frame: bool,
}

fn video_edit(file: &mut File, movie: &Atom) -> io::Result<Option<VideoEdit>> {
    let Some((video, media)) = track(file, movie, b"vide")? else {
        return Ok(None);
    };
    let Some((edit, start)) = simple_edit(file, &video)? else {
        return Ok(None);
    };
    let movie_header = child(file, movie, b"mvhd")?;
    let media_header = child(file, &media, b"mdhd")?;
    let (scale, _) = clock(file, &movie_header)?;
    let (media_scale, samples) = clock(file, &media_header)?;
    let edit_length = u128::from(edit.value) * u128::from(media_scale);
    let sample_length = u128::from(samples.value) * u128::from(scale);
    let holds_last_frame =
        start == 0 && edit_length > sample_length + u128::from(scale.max(media_scale));
    // A single edit can end just before the last sample ends due to movie-clock rounding.
    let rounded_end = edit.value > 0
        && edit_length < sample_length
        && sample_length - edit_length < u128::from(media_scale);
    Ok((holds_last_frame || rounded_end).then_some(VideoEdit {
        ticks: edit.value,
        scale,
        holds_last_frame,
    }))
}

#[derive(Default)]
pub(super) struct Presentation {
    pub implicit_aac: bool,
    edit: Option<VideoEdit>,
}

impl Presentation {
    pub fn read(path: &Path, copies_aac: bool, transcodes_video: bool) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let Some(movie) = progressive_movie(&mut file)? else {
            return Ok(Self::default());
        };
        let implicit_aac = copies_aac
            && audio_roll_groups(&mut file, &movie)?
                .is_some_and(|g| g.description.is_none() && g.mapping.is_none());
        Ok(Self {
            implicit_aac,
            edit: if transcodes_video {
                video_edit(&mut file, &movie)?
            } else {
                None
            },
        })
    }

    pub fn edit_timescale(&self) -> Option<u32> {
        self.edit.as_ref().map(|edit| edit.scale)
    }

    pub fn holds_last_frame(&self) -> bool {
        self.edit.as_ref().is_some_and(|edit| edit.holds_last_frame)
    }

    pub fn finish(&self, path: &Path) -> io::Result<()> {
        if !self.implicit_aac && self.edit.is_none() {
            return Ok(());
        }
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        let movie = progressive_movie(&mut file)?.ok_or_else(invalid_atom)?;
        if self.implicit_aac {
            let groups = audio_roll_groups(&mut file, &movie)?.ok_or_else(invalid_atom)?;
            // libav generates roll groups for all AAC tracks. Free-space atoms keep offsets
            // and the byte budget intact when the source uses Apple's implicit encoder delay.
            for start in [groups.description, groups.mapping].into_iter().flatten() {
                file.seek(SeekFrom::Start(start + 4))?;
                file.write_all(b"free")?;
            }
        }
        if let Some(source) = &self.edit {
            let (video, _) = track(&mut file, &movie, b"vide")?.ok_or_else(invalid_atom)?;
            let (edit, start) = simple_edit(&mut file, &video)?.ok_or_else(invalid_atom)?;
            if source.holds_last_frame && start != 0 {
                return Err(invalid_atom());
            }
            let mh = child(&mut file, &movie, b"mvhd")?;
            let th = child(&mut file, &video, b"tkhd")?;
            let (scale, movie_duration) = clock(&mut file, &mh)?;
            let ticks = (u128::from(source.ticks) * u128::from(scale)
                + u128::from(source.scale) / 2)
                / u128::from(source.scale);
            let ticks = u64::try_from(ticks).map_err(|_| invalid_atom())?;
            edit.write(&mut file, ticks)?;
            DurationField::read(&mut file, &th, 20, 28)?.write(&mut file, ticks)?;
            movie_duration.write(&mut file, ticks.max(movie_duration.value))?;
        }
        Ok(())
    }
}
