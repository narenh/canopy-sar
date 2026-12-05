mod ffi;
mod pipeline;
mod mux;
mod render;
mod server;
mod session;
mod source;
mod subtitle;
mod subserve;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use std::io::{BufWriter, Read, Write};
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "Canopy+ Spatial Audio renderer")]
struct Cli { #[command(subcommand)] cmd: Cmd }

#[derive(Subcommand)]
enum Cmd {
    /// Print versions of the linked components.
    Version,
    /// Run the HTTP server.
    Serve {
        /// Address and port to listen on. 32402 by default: Plex uses 32400, 32401 (local), 32410-32414 and 32600.
        #[arg(long, env = "CANOPY_SAR_LISTEN", default_value = "0.0.0.0:32402")] listen: String,
        /// The URL clients reach this server at (reported by /v1/identity), e.g. https://sar.example.net.
        #[arg(long, env = "CANOPY_SAR_BASE_URL")] base_url: Option<String>,
        /// Media server hosts this server may read from (repeat, or comma-separate; ".suffix" matches subdomains). Default: any.
        #[arg(long = "allow-host", env = "CANOPY_SAR_ALLOW_HOSTS", value_delimiter = ',')] allow_hosts: Vec<String>,
        /// Request-accepting threads (each response then streams on its own thread).
        #[arg(long, default_value_t = 4)] threads: usize,
        /// Rendered fragments kept per output for repeated and overlapping ranges.
        #[arg(long, env = "CANOPY_SAR_FRAGMENT_CACHE", default_value_t = 6)] fragment_cache: usize,
        /// Seconds an unused output (and the token it reads with) is kept.
        #[arg(long, default_value_t = 900)] idle_secs: u64,
        /// Megabytes of built subtitle tracks kept in memory.
        #[arg(long, env = "CANOPY_SAR_SUBTITLE_CACHE_MB", default_value_t = 256)] subtitle_cache_mb: u64,
        /// Where subtitle tracks read by a whole-file scan are kept (files without subtitle Cues).
        #[arg(long, env = "CANOPY_SAR_SUBTITLE_DIR")] subtitle_dir: Option<PathBuf>,
    },
    /// Write one audio track's demuxed packets to a packet file (validation input for tools/aether-reference).
    DumpPackets { input: PathBuf, #[arg(long)] audio: usize, output: PathBuf },
    /// Compare two PCM record files: positions, then every 24-bit sample.
    ComparePcm { a: PathBuf, b: PathBuf, #[arg(long)] channels: usize },
    /// Render a Matroska file to the fragmented MP4 the server serves.
    Render {
        input: PathBuf, output: PathBuf,
        #[arg(long)] audio: usize,
        #[arg(long, default_value = "7.1.4")] layout: String,
        /// Render the fragments last to first (each one then starts from a seek).
        #[arg(long)] reverse: bool,
        /// Write the decision log here.
        #[arg(long)] trace: Option<PathBuf>,
        /// Start at this fragment (a seek: the renderer restarts there) and render to the end.
        #[arg(long)] from: Option<usize>,
        /// Write the audio packets fed to the renderer to this packet file.
        #[arg(long)] dump_packets: Option<PathBuf>,
    },
    /// Write one subtitle track of a Matroska file as .sup, .srt or .ass (what /v1/subtitle serves).
    Subtitle {
        input: PathBuf, output: PathBuf,
        /// Stream index (FFmpeg's, as Plex reports it).
        #[arg(long)] stream: usize,
        /// sup, srt, ass or vtt; default: the track's own.
        #[arg(long)] format: Option<String>,
        /// Read the whole file instead of using the Cues.
        #[arg(long)] scan: bool,
        #[arg(long, default_value_t = 8)] threads: usize,
    },
    /// Render a packet file to a PCM record file (validation).
    RenderPcm {
        input: PathBuf, output: PathBuf,
        #[arg(long)] codec: String,
        #[arg(long, default_value = "7.1.4")] layout: String,
        /// Write the decision log here.
        #[arg(long)] trace: Option<PathBuf>,
    },
}

/// Packet file: "CSPK" then per packet i64 pts48 (i64::MIN unset), u32 size, bytes; little-endian.
fn read_packets(path: &PathBuf) -> anyhow::Result<Vec<(Option<i64>, Vec<u8>)>> {
    let mut b = Vec::new();
    std::fs::File::open(path)?.read_to_end(&mut b)?;
    if &b[..4] != b"CSPK" { bail!("not a packet file"); }
    let mut i = 4; let mut out = Vec::new();
    while i + 12 <= b.len() {
        let pts = i64::from_le_bytes(b[i..i + 8].try_into()?);
        let n = u32::from_le_bytes(b[i + 8..i + 12].try_into()?) as usize;
        out.push((if pts == i64::MIN { None } else { Some(pts) }, b[i + 12..i + 12 + n].to_vec()));
        i += 12 + n;
    }
    Ok(out)
}

/// PCM record file: per record i64 position, u32 frames, frames × channels × 3 bytes.
fn read_records(path: &PathBuf, channels: usize) -> anyhow::Result<Vec<(i64, u32, Vec<u8>)>> {
    let b = std::fs::read(path)?;
    let mut i = 0; let mut out = Vec::new();
    while i + 12 <= b.len() {
        let pos = i64::from_le_bytes(b[i..i + 8].try_into()?);
        let n = u32::from_le_bytes(b[i + 8..i + 12].try_into()?);
        let len = n as usize * channels * 3;
        out.push((pos, n, b[i + 12..i + 12 + len].to_vec()));
        i += 12 + len;
    }
    Ok(out)
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,truehd=error")).init();
    match Cli::parse().cmd {
        Cmd::Version => {
            println!("canopy-sar {}", env!("CARGO_PKG_VERSION"));
            println!("FFmpeg {}", ffi::version_string());
            println!("{}", render::truehd::TrueHDDecoder::version());
            println!("dsp backend {}", render::vdsp::BACKEND);
        }
        Cmd::Serve { listen, base_url, allow_hosts, threads, fragment_cache, idle_secs, subtitle_cache_mb, subtitle_dir } => {
            let subtitle_dir = subtitle_dir.unwrap_or_else(|| std::env::temp_dir().join("canopy-sar-subtitles"));
            server::serve(server::Config { listen, base_url, allow_hosts, threads, fragment_cache, idle: std::time::Duration::from_secs(idle_secs),
                subtitle_cache_bytes: subtitle_cache_mb << 20, subtitle_dir })?;
        }
        Cmd::DumpPackets { input, audio, output } => {
            let mut d = source::demux::Demuxer::open(Box::new(source::io::FileSource::open(&input)?), false)?;
            d.select(&[audio]);
            let tb = d.time_base(audio);
            let mut w = BufWriter::new(std::fs::File::create(&output)?);
            w.write_all(b"CSPK")?;
            let mut n = 0;
            while let Some(p) = d.read()? {
                if p.stream != audio { continue; }
                let ts = if p.pts != ffi::NOPTS { p.pts } else { p.dts };
                let pts48 = if ts == ffi::NOPTS { i64::MIN } else { source::demux::rescale(ts, tb, source::demux::TB48K) };
                w.write_all(&pts48.to_le_bytes())?;
                w.write_all(&(p.data.len() as u32).to_le_bytes())?;
                w.write_all(&p.data)?;
                n += 1;
            }
            eprintln!("{n} packets");
        }
        Cmd::ComparePcm { a, b, channels } => {
            let ra = read_records(&a, channels)?; let rb = read_records(&b, channels)?;
            let pa: Vec<_> = ra.iter().map(|r| (r.0, r.1)).collect(); let pb: Vec<_> = rb.iter().map(|r| (r.0, r.1)).collect();
            let sa: Vec<u8> = ra.into_iter().flat_map(|r| r.2).collect(); let sb: Vec<u8> = rb.into_iter().flat_map(|r| r.2).collect();
            let s24 = |b: &[u8], k: usize| { let v = b[3 * k] as i32 | (b[3 * k + 1] as i32) << 8 | (b[3 * k + 2] as i32) << 16; if v & 0x800000 != 0 { v - (1 << 24) } else { v } };
            let n = sa.len().min(sb.len()) / 3;
            let (mut diff, mut max, mut first) = (0usize, 0i32, None);
            for k in 0..n { if sa[3 * k..3 * k + 3] != sb[3 * k..3 * k + 3] {
                let d = (s24(&sa, k) - s24(&sb, k)).abs(); diff += 1; max = max.max(d);
                if first.is_none() { first = Some((k / channels, k % channels)); } } }
            println!("records {} / {}, positions {}, samples {} / {}, differing {diff}, max {max} LSB, first {first:?}, {}",
                pa.len(), pb.len(), if pa == pb { "equal" } else { "DIFFER" }, sa.len() / 3, sb.len() / 3,
                if pa == pb && sa == sb { "BIT-IDENTICAL" } else { "DIFFERENT" });
            if !(pa == pb && sa == sb) { std::process::exit(1); }
        }
        Cmd::Render { input, output, audio, layout, reverse, trace, from, dump_packets } => {
            let layout = render::layout::Layout::parse(&layout).context("layout")?;
            if let Some(t) = trace { render::trace::enable(Box::new(BufWriter::new(std::fs::File::create(t)?))); }
            let started = std::time::Instant::now();
            let mut s = session::Session::open(Box::new(source::io::FileSource::open(&input)?), audio, layout)?;
            let plan = s.plan.clone();
            eprintln!("{} {}, {} fragments, {} bytes, planned in {:.2} s", s.codec.name(), layout.name(),
                plan.fragments.len(), plan.total_size, started.elapsed().as_secs_f64());
            let mut f = std::fs::File::create(&output)?;
            f.set_len(plan.total_size)?;
            use std::io::{Seek, SeekFrom};
            f.write_all(&plan.init.bytes)?; f.write_all(&plan.sidx)?;
            if let Some(p) = dump_packets {
                let mut w = BufWriter::new(std::fs::File::create(p)?);
                w.write_all(b"CSPK")?;
                s.dump = Some(w);
            }
            let mut ks: Vec<usize> = (from.unwrap_or(0)..plan.fragments.len()).collect();
            if reverse { ks.reverse(); }
            let t = std::time::Instant::now();
            for k in ks {
                let b = s.render(k)?;
                f.seek(SeekFrom::Start(plan.fragments[k].offset))?;
                f.write_all(&b)?;
            }
            let secs = plan.duration_ns as f64 * 1e-9;
            let el = t.elapsed().as_secs_f64();
            render::trace::disable();
            if let Some(mut w) = s.dump.take() { w.flush()?; }
            eprintln!("rendered {secs:.1} s in {el:.2} s: {:.1}x real time, {} decoder errors", secs / el, s.errors());
        }
        Cmd::Subtitle { input, output, stream, format, scan, threads } => {
            let format = match format { Some(f) => Some(subtitle::Format::parse(&f).context("format: sup, srt, ass or vtt")?), None => None };
            let t = std::time::Instant::now();
            let mut src = source::io::FileSource::open(&input)?;
            let r = subtitle::resolve(&mut src, stream, format)?;
            let file = std::fs::File::open(&input)?;
            let stats = subtitle::Stats::default();
            let (events, how) = match (&r.source, scan) {
                (subtitle::Source::Cues(c), false) => (subtitle::collect_by_cues(&file, &r.head, &r.track, c, threads, &stats)?, format!("{} cues", c.len())),
                _ => (subtitle::scan(&file, &r.head, 8 << 20, &stats, &|_| {})?.remove(&r.track.number).unwrap_or_default(), "full scan".into()),
            };
            let bytes = subtitle::write(&r.track, &events, r.format)?;
            std::fs::write(&output, &bytes)?;
            eprintln!("{} track {} ({}): {} events from {how}, {} bytes; {} reads, {} bytes read, in {:.2} s",
                r.track.codec_id, r.track.number, r.format.name(), events.len(), bytes.len(),
                stats.requests.load(std::sync::atomic::Ordering::Relaxed), stats.bytes.load(std::sync::atomic::Ordering::Relaxed), t.elapsed().as_secs_f64());
        }
        Cmd::RenderPcm { input, output, codec, layout, trace } => {
            let codec = pipeline::ObjectCodec::parse(&codec).context("codec: truehd or dtsx")?;
            let layout = render::layout::Layout::parse(&layout).context("layout")?;
            if let Some(t) = trace { render::trace::enable(Box::new(BufWriter::new(std::fs::File::create(t)?))); }
            let packets = read_packets(&input)?;
            let dtsx = if codec == pipeline::ObjectCodec::Dtsx { Some(pipeline::dtsx_decoder_for(packets.iter().map(|p| p.1.as_slice()))?) } else { None };
            let mut bridge = pipeline::new_bridge(codec, layout, dtsx)?;
            let mut w = BufWriter::new(std::fs::File::create(&output)?);
            let started = std::time::Instant::now();
            let mut frames = 0usize;
            let mut emit = |chunks: Vec<render::bridge::PcmChunk>, w: &mut BufWriter<std::fs::File>| -> anyhow::Result<()> {
                for c in chunks {
                    w.write_all(&c.position.to_le_bytes())?; w.write_all(&(c.frames as u32).to_le_bytes())?; w.write_all(&c.data)?;
                    frames += c.frames;
                }
                Ok(())
            };
            for (pts, data) in &packets {
                bridge.feed(data, *pts);
                emit(bridge.take(), &mut w)?;
            }
            bridge.flush();
            emit(bridge.take(), &mut w)?;
            render::trace::disable();
            let secs = frames as f64 / 48_000.0;
            eprintln!("{frames} frames ({secs:.1} s) in {:.2} s: {:.1}x real time, {} errors", started.elapsed().as_secs_f64(), secs / started.elapsed().as_secs_f64(), bridge.errors);
        }
    }
    Ok(())
}

