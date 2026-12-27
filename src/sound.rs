//! The sound of an export: copied as it is, or stretched at the same pitch where the clip is slowed.

use crate::timing::{Piece, TimeMap};
use ffmpeg_next::{
    self as ff, codec, ffi, filter,
    format::{
        Sample,
        context::{Input, Output},
        sample::Type as Layout,
    },
    frame,
    media::Type,
};
use std::{collections::VecDeque, path::Path};

pub struct Sound(Option<Track>);

struct Track {
    packets: Packets,
    from: ff::Rational,
    stream: usize,
    waiting: Option<ff::Packet>,
}
enum Packets {
    Copied {
        input: Input,
        stream: usize,
        shift: i64,
        end: f64,
    },
    Encoded(VecDeque<ff::Packet>),
}

impl Sound {
    /// Adds a sound track to `output`, if the clip has one. `copy` false encodes it again in any case.
    pub fn open(
        clip: &Path,
        map: &TimeMap,
        copy: bool,
        output: &mut Output,
    ) -> anyhow::Result<Self> {
        let mut input = ff::format::input(clip)?;
        let Some((stream, from, parameters)) = input
            .streams()
            .best(Type::Audio)
            .map(|s| (s.index(), s.time_base(), s.parameters()))
        else {
            return Ok(Self(None));
        };
        for mut other in input.streams_mut() {
            if other.index() != stream {
                // SAFETY: the stream belongs to `input`, which is borrowed for this loop.
                unsafe { (*other.as_mut_ptr()).discard = ffi::AVDiscard::AVDISCARD_ALL }
            }
        }
        let start = map.pieces.first().map_or(0., |p| p.source);
        let at = (start * 1e6) as i64;
        input.seek(at, ..at)?;
        let aac = ff::encoder::find(codec::Id::AAC);
        let (packets, from, index) =
            if copy && !map.has_slow_parts() && parameters.id() == codec::Id::AAC {
                let mut track = output.add_stream(aac)?;
                track.set_parameters(parameters);
                let shift = (start / f64::from(from)).round() as i64;
                (
                    Packets::Copied {
                        input,
                        stream,
                        shift,
                        end: map.duration,
                    },
                    from,
                    track.index(),
                )
            } else {
                let Some((packets, encoder)) = encode(clip, &map.pieces)? else {
                    return Ok(Self(None));
                };
                let mut track = output.add_stream(aac)?;
                track.set_parameters(&encoder);
                (
                    Packets::Encoded(packets),
                    encoder.time_base(),
                    track.index(),
                )
            };
        // SAFETY: the stream was just added to `output`, which gives every stream its parameters.
        unsafe {
            (*(*output.stream_mut(index).expect("just added").as_mut_ptr()).codecpar).codec_tag = 0
        };
        Ok(Self(Some(Track {
            packets,
            from,
            stream: index,
            waiting: None,
        })))
    }

    /// Writes what belongs before `time`, counted from the start of the export.
    pub fn write_until(&mut self, time: f64, output: &mut Output) -> anyhow::Result<()> {
        let Some(track) = &mut self.0 else {
            return Ok(());
        };
        while let Some(mut packet) = track.waiting.take().or_else(|| track.packets.next()) {
            let at = packet.pts().unwrap_or(0) as f64 * f64::from(track.from);
            if at > time {
                track.waiting = Some(packet);
                return Ok(());
            }
            packet.set_stream(track.stream);
            packet.set_position(-1);
            packet.rescale_ts(
                track.from,
                output
                    .stream(track.stream)
                    .expect("the sound track exists")
                    .time_base(),
            );
            packet.write_interleaved(output)?;
        }
        Ok(())
    }
}

impl Packets {
    fn next(&mut self) -> Option<ff::Packet> {
        let (input, stream, shift, end) = match self {
            Self::Encoded(packets) => return packets.pop_front(),
            Self::Copied {
                input,
                stream,
                shift,
                end,
            } => (input, *stream, *shift, *end),
        };
        let base = f64::from(input.stream(stream)?.time_base());
        loop {
            let mut packet = ff::Packet::empty();
            packet.read(input).ok()?;
            if packet.stream() != stream {
                continue;
            }
            let pts = packet.pts().unwrap_or(0) - shift;
            if pts < 0 {
                continue;
            }
            if pts as f64 * base >= end {
                return None;
            }
            packet.set_pts(Some(pts));
            packet.set_dts(Some(pts));
            return Some(packet);
        }
    }
}

/// The clip's sound with its pieces put together at their speeds, as floating point numbers.
pub struct Reader {
    input: Input,
    stream: usize,
    base: ff::Rational,
    decoder: ff::decoder::Audio,
    graph: filter::Graph,
    end: f64,
    finished: bool,
    pub rate: u32,
    pub layout: ff::ChannelLayout,
}

impl Reader {
    /// `rate`: samples a second, or the clip's own. `block`: samples in each frame, or any number.
    pub fn open(
        clip: &Path,
        pieces: &[Piece],
        rate: Option<u32>,
        stereo: bool,
        block: Option<u32>,
    ) -> anyhow::Result<Option<Self>> {
        let mut input = ff::format::input(clip)?;
        let Some((stream, base, parameters)) = input
            .streams()
            .best(Type::Audio)
            .map(|s| (s.index(), s.time_base(), s.parameters()))
        else {
            return Ok(None);
        };
        for mut other in input.streams_mut() {
            if other.index() != stream {
                // SAFETY: the stream belongs to `input`, which is borrowed for this loop.
                unsafe { (*other.as_mut_ptr()).discard = ffi::AVDiscard::AVDISCARD_ALL }
            }
        }
        let at = (pieces.first().map_or(0., |p| p.source) * 1e6) as i64;
        input.seek(at, ..at)?;
        let decoder = codec::context::Context::from_parameters(parameters)?
            .decoder()
            .audio()?;
        let from = if decoder.channel_layout().bits() == 0 {
            ff::ChannelLayout::default(decoder.channels() as i32)
        } else {
            decoder.channel_layout()
        };
        let layout = if from.channels() == 1 && !stereo {
            ff::ChannelLayout::MONO
        } else {
            ff::ChannelLayout::STEREO
        };
        let rate = rate.unwrap_or(decoder.rate());
        let mut graph = filter::Graph::new();
        let find =
            |name| filter::find(name).ok_or_else(|| anyhow::anyhow!("FFmpeg has no {name} filter"));
        graph.add(
            &find("abuffer")?,
            "in",
            &format!(
                "time_base={base}:sample_rate={}:sample_fmt={}:channel_layout=0x{:x}",
                decoder.rate(),
                decoder.format().name(),
                from.bits()
            ),
        )?;
        graph.add(&find("abuffersink")?, "out", "")?;
        graph.output("in", 0)?.input("out", 0)?.parse(&arrangement(
            pieces,
            rate,
            if layout == ff::ChannelLayout::MONO {
                "mono"
            } else {
                "stereo"
            },
        ))?;
        graph.validate()?;
        if let Some(block) = block {
            graph
                .get("out")
                .expect("just added")
                .sink()
                .set_frame_size(block)
        }
        let end = pieces.last().map_or(0., |p| p.source + p.length);
        Ok(Some(Self {
            input,
            stream,
            base,
            decoder,
            graph,
            end,
            finished: false,
            rate,
            layout,
        }))
    }

    /// Nothing after the last piece.
    pub fn next(&mut self) -> anyhow::Result<Option<frame::Audio>> {
        let mut sound = frame::Audio::empty();
        loop {
            if self
                .graph
                .get("out")
                .expect("added in open")
                .sink()
                .frame(&mut sound)
                .is_ok()
            {
                return Ok(Some(sound));
            }
            if self.finished {
                return Ok(None);
            }
            let mut packet = ff::Packet::empty();
            let more = packet.read(&mut self.input).is_ok()
                && packet.pts().unwrap_or(0) as f64 * f64::from(self.base) < self.end + 0.5;
            if more && packet.stream() != self.stream {
                continue;
            }
            if more {
                self.decoder.send_packet(&packet)?
            } else {
                self.decoder.send_eof()?;
                self.finished = true
            }
            let mut decoded = frame::Audio::empty();
            while self.decoder.receive_frame(&mut decoded).is_ok() {
                // The filters refuse more once every piece is complete.
                if self
                    .graph
                    .get("in")
                    .expect("added in open")
                    .source()
                    .add(&decoded)
                    .is_err()
                {
                    break;
                }
            }
            if self.finished {
                self.graph
                    .get("in")
                    .expect("added in open")
                    .source()
                    .flush()?;
            }
        }
    }
}

/// Encodes the pieces as AAC.
fn encode(
    clip: &Path,
    pieces: &[Piece],
) -> anyhow::Result<Option<(VecDeque<ff::Packet>, ff::encoder::Audio)>> {
    // AAC takes blocks of this many samples.
    let Some(mut reader) = Reader::open(clip, pieces, None, false, Some(1024))? else {
        return Ok(None);
    };
    let aac = ff::encoder::find(codec::Id::AAC).ok_or(ff::Error::EncoderNotFound)?;
    let mut encoder = codec::context::Context::new_with_codec(aac)
        .encoder()
        .audio()?;
    encoder.set_rate(reader.rate as i32);
    encoder.set_channel_layout(reader.layout);
    encoder.set_format(Sample::F32(Layout::Planar));
    encoder.set_bit_rate(256_000);
    encoder.set_time_base((1, reader.rate as i32));
    encoder.set_flags(codec::Flags::GLOBAL_HEADER);
    let mut encoder = encoder.open_as(aac)?;
    let (mut packets, mut written) = (VecDeque::new(), 0);
    while let Some(mut sound) = reader.next()? {
        sound.set_pts(Some(written));
        written += sound.samples() as i64;
        encoder.send_frame(&sound)?;
        collect(&mut encoder, &mut packets);
    }
    encoder.send_eof()?;
    collect(&mut encoder, &mut packets);
    Ok(Some((packets, encoder)))
}

fn collect(encoder: &mut ff::encoder::Audio, packets: &mut VecDeque<ff::Packet>) {
    loop {
        let mut packet = ff::Packet::empty();
        if encoder.receive_packet(&mut packet).is_err() {
            return;
        }
        packets.push_back(packet);
    }
}

/// FFmpeg's description of cutting out each piece, stretching it, and joining them.
fn arrangement(pieces: &[Piece], rate: u32, layout: &str) -> String {
    let n = pieces.len();
    let mut text = format!("[in]asplit={n}");
    for i in 0..n {
        text += &format!("[s{i}]")
    }
    for (i, p) in pieces.iter().enumerate() {
        text += &format!(
            ";[s{i}]atrim=start={}:end={},asetpts=PTS-STARTPTS",
            p.source,
            p.source + p.length
        );
        // One step can at most halve the speed.
        let mut tempo = 1. / p.slowdown;
        while tempo < 0.5 {
            text += ",atempo=0.5";
            tempo *= 2.
        }
        if tempo != 1. {
            text += &format!(",atempo={tempo}")
        }
        // Stretching drops a little at the end, which would add up over several slow parts.
        if p.slowdown != 1. {
            text += &format!(",apad,atrim=end={}", p.length * p.slowdown)
        }
        text += &format!("[p{i}]");
    }
    text.push(';');
    for i in 0..n {
        text += &format!("[p{i}]")
    }
    text + &format!(
        "concat=n={n}:v=0:a=1,aformat=sample_fmts=fltp:sample_rates={rate}:channel_layouts={layout}[out]"
    )
}
