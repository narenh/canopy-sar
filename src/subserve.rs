//! /v1/subtitle: building subtitle tracks for the server, with a bounded in-memory cache, and
//! the whole-file scan for files whose subtitle tracks have no Cues (run once in the background,
//! its tracks kept on disk).

use crate::source::http::{redact, HttpSource, Shared};
use crate::subtitle::{self, Format, Source};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const READ_THREADS: usize = 16;
const SCAN_CHUNK: usize = 8 << 20;
/// The scan directory is trimmed (oldest first) to this size.
const DIR_CAP: u64 = 2 << 30;

pub struct Built { pub bytes: Vec<u8>, pub format: Format, pub etag: String }

pub enum Outcome { Ready(Arc<Built>), Scanning(String), ScanFailed(String) }

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key { src: String, size: u64, stream: usize }

struct ScanJob { read: Arc<AtomicU64>, total: u64, started: Instant, failed: Option<String> }

pub struct Subs {
    cap: u64,
    dir: PathBuf,
    /// Most recently used last.
    cache: Mutex<Vec<(Key, Arc<Built>)>>,
    building: Mutex<HashMap<Key, Arc<Mutex<()>>>>,
    scans: Arc<Mutex<HashMap<(String, u64), ScanJob>>>,
}

fn hash<T: std::hash::Hash>(v: T) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

impl Subs {
    pub fn new(cap: u64, dir: PathBuf) -> Subs {
        Subs { cap, dir, cache: Mutex::new(Vec::new()), building: Mutex::new(HashMap::new()), scans: Arc::new(Mutex::new(HashMap::new())) }
    }

    fn cached(&self, k: &Key) -> Option<Arc<Built>> {
        let mut c = self.cache.lock().unwrap();
        let i = c.iter().position(|e| &e.0 == k)?;
        let e = c.remove(i);
        let b = e.1.clone();
        c.push(e);
        Some(b)
    }

    fn insert(&self, k: Key, b: Arc<Built>) {
        let mut c = self.cache.lock().unwrap();
        c.retain(|e| e.0 != k);
        c.push((k, b));
        let mut total: u64 = c.iter().map(|e| e.1.bytes.len() as u64).sum();
        while total > self.cap && c.len() > 1 { total -= c.remove(0).1.bytes.len() as u64; }
    }

    fn file_for(&self, src: &str, size: u64, track: u64) -> PathBuf {
        self.dir.join(format!("{:016x}.track", hash((redact(src), size, track))))
    }

    /// The track for (src, stream), in `format` or its own. Checks the token with the media server
    /// on every call, cached or not.
    pub fn get(&self, src: &str, stream: usize, format: Option<Format>, token: Option<String>) -> anyhow::Result<Outcome> {
        let shared = Shared::open(src, token)?;
        let key = Key { src: redact(src), size: shared.size(), stream };
        if let Some(b) = self.cached(&key) { return check(b, format).map(Outcome::Ready); }
        let lock = self.building.lock().unwrap().entry(key.clone()).or_default().clone();
        let r = {
            let _g = lock.lock().unwrap();
            self.build(src, &key, shared, stream, format)
        };
        // Dropped once nobody else holds or waits on it.
        let mut b = self.building.lock().unwrap();
        if Arc::strong_count(&lock) == 2 { b.remove(&key); }
        r
    }

    fn build(&self, src: &str, key: &Key, shared: Arc<Shared>, stream: usize, format: Option<Format>) -> anyhow::Result<Outcome> {
        if let Some(b) = self.cached(key) { return check(b, format).map(Outcome::Ready); }

        let t = Instant::now();
        let mut hs = HttpSource { shared: shared.clone() };
        let r = subtitle::resolve(&mut hs, stream, format)?;
        let resolved_ms = t.elapsed().as_millis();
        let stats = subtitle::Stats::default();
        let events = match &r.source {
            Source::Cues(cues) => subtitle::collect_by_cues(shared.as_ref(), &r.head, &r.track, cues, READ_THREADS, &stats)?,
            Source::Scan => {
                let path = self.file_for(src, shared.size(), r.track.number);
                match std::fs::read(&path) {
                    Ok(b) => decode_events(&b)?,
                    Err(_) => return Ok(self.scan(src, shared, r.head)),
                }
            }
        };
        let bytes = subtitle::write(&r.track, &events, r.format)?;
        log::info!("subtitle {} stream {stream} ({}, track {}): {} events, {} bytes as .{}; {} reads, {} bytes read, {} ms ({} ms to read the header)",
            key.src, r.track.codec_id, r.track.number, events.len(), bytes.len(), r.format.name(),
            stats.requests.load(Ordering::Relaxed), stats.bytes.load(Ordering::Relaxed), t.elapsed().as_millis(), resolved_ms);
        let etag = format!("\"{:016x}\"", hash((env!("CARGO_PKG_VERSION"), &key.src, key.size, stream, r.format.name(), bytes.len(), hash(&bytes))));
        let b = Arc::new(Built { bytes, format: r.format, etag });
        self.insert(key.clone(), b.clone());
        Ok(Outcome::Ready(b))
    }

    /// Starts (or reports on) the whole-file scan of `src`.
    fn scan(&self, src: &str, shared: Arc<Shared>, head: crate::mux::ebml::MkvHead) -> Outcome {
        let id = (redact(src), shared.size());
        let mut scans = self.scans.lock().unwrap();
        if let Some(j) = scans.get(&id) {
            if let Some(f) = &j.failed { return Outcome::ScanFailed(format!("the whole-file read for subtitles failed: {f}")); }
            let read = j.read.load(Ordering::Relaxed);
            let secs = j.started.elapsed().as_secs_f64();
            let eta = if read > 0 { (j.total.saturating_sub(read)) as f64 * secs / read as f64 } else { 0.0 };
            return Outcome::Scanning(format!("the file has no subtitle Cues, so it is being read whole: {:.1} of {:.1} GB, about {:.0} s left",
                read as f64 / 1e9, j.total as f64 / 1e9, eta));
        }
        let read = Arc::new(AtomicU64::new(0));
        scans.insert(id.clone(), ScanJob { read: read.clone(), total: head.segment_end, started: Instant::now(), failed: None });
        drop(scans);
        let dir = self.dir.clone();
        let files: HashMap<u64, PathBuf> = head.tracks.iter().filter(|t| t.kind == 0x11).map(|t| (t.number, self.file_for(src, shared.size(), t.number))).collect();
        let name = id.0.clone();
        // A finished job is removed (later requests read its files); a failed one stays, reported.
        let scans = self.scans.clone();
        std::thread::spawn(move || {
            let t = Instant::now();
            let stats = subtitle::Stats::default();
            let r = subtitle::scan(shared.as_ref(), &head, SCAN_CHUNK, &stats, &|p| read.store(p, Ordering::Relaxed));
            let result = r.and_then(|tracks| {
                std::fs::create_dir_all(&dir)?;
                for (n, events) in &tracks {
                    let tmp = files[n].with_extension("tmp");
                    std::fs::write(&tmp, encode_events(events))?;
                    std::fs::rename(&tmp, &files[n])?;
                }
                trim_dir(&dir);
                Ok(tracks.values().map(|v| v.len()).sum::<usize>())
            });
            match result {
                Ok(n) => {
                    log::info!("subtitle scan of {name}: {n} events in all subtitle tracks, {} reads, {} bytes, {} s",
                        stats.requests.load(Ordering::Relaxed), stats.bytes.load(Ordering::Relaxed), t.elapsed().as_secs());
                    scans.lock().unwrap().remove(&id);
                }
                Err(e) => {
                    log::warn!("subtitle scan of {name} failed: {e:#}");
                    if let Some(j) = scans.lock().unwrap().get_mut(&id) { j.failed = Some(format!("{e:#}")); }
                }
            }
        });
        Outcome::Scanning("the file has no subtitle Cues, so it is being read whole once; try again shortly".into())
    }
}

fn check(b: Arc<Built>, format: Option<Format>) -> anyhow::Result<Arc<Built>> {
    if let Some(f) = format { if f != b.format {
        return Err(subtitle::Unsupported(format!("this track is served as format={}", b.format.name())).into());
    } }
    Ok(b)
}

/// Scanned events on disk: per event i64 start, i64 duration (i64::MIN none), u64 pos, u32 len, data.
fn encode_events(events: &[subtitle::Event]) -> Vec<u8> {
    let mut out = Vec::new();
    for e in events {
        out.extend_from_slice(&e.start_ns.to_le_bytes());
        out.extend_from_slice(&e.duration_ns.unwrap_or(i64::MIN).to_le_bytes());
        out.extend_from_slice(&e.pos.to_le_bytes());
        out.extend_from_slice(&(e.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&e.data);
    }
    out
}

fn decode_events(b: &[u8]) -> anyhow::Result<Vec<subtitle::Event>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 28 <= b.len() {
        let start_ns = i64::from_le_bytes(b[i..i + 8].try_into()?);
        let d = i64::from_le_bytes(b[i + 8..i + 16].try_into()?);
        let pos = u64::from_le_bytes(b[i + 16..i + 24].try_into()?);
        let n = u32::from_le_bytes(b[i + 24..i + 28].try_into()?) as usize;
        anyhow::ensure!(i + 28 + n <= b.len(), "truncated subtitle file");
        out.push(subtitle::Event { start_ns, duration_ns: (d != i64::MIN).then_some(d), data: b[i + 28..i + 28 + n].to_vec(), pos });
        i += 28 + n;
    }
    Ok(out)
}

fn trim_dir(dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd.filter_map(|e| e.ok()).filter_map(|e| {
        let m = e.metadata().ok()?;
        if e.path().extension()? != "track" { return None; }
        Some((m.modified().ok()?, m.len(), e.path()))
    }).collect();
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (_, len, p) in files {
        if total <= DIR_CAP { break; }
        if std::fs::remove_file(&p).is_ok() { total -= len; }
    }
}
