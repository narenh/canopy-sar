//! The HTTP server. One output per (source URL, audio stream, layout); its bytes are fixed by the
//! plan, so any range is served by rendering only the fragments it overlaps.
//!
//!   GET|HEAD /v1/render.mp4?src=<part URL>&audio=<stream index>&layout=7.1.4|9.1.6
//!   GET|HEAD /v1/render.mp4?server=<Plex base URL>&part=<part key>&audio=..&layout=..
//!            with the Plex token in the X-Plex-Token header
//!   GET      /v1/identity   what this is, versions, layouts, base URL
//!   GET      /healthz       "ok"

use crate::mux::plan::Plan;
use crate::render::layout::Layout;
use crate::session::Session;
use crate::source::http::{redact, HttpSource, Shared, Unauthorized};
use anyhow::bail;
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

pub struct Config {
    pub listen: String,
    pub base_url: Option<String>,
    pub allow_hosts: Vec<String>,
    pub threads: usize,
    pub fragment_cache: usize,
    pub idle: Duration,
    pub subtitle_cache_bytes: u64,
    pub subtitle_dir: std::path::PathBuf,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key { src: String, audio: usize, layout: Layout }

struct Entry {
    plan: Arc<Plan>,
    shared: Arc<Shared>,
    session: Mutex<Session>,
    cache: Mutex<Vec<(usize, Arc<Vec<u8>>)>>,
    cache_cap: usize,
    prefetching: AtomicBool,
    last_used: Mutex<Instant>,
    etag: String,
}

impl Entry {
    fn cached(&self, k: usize) -> Option<Arc<Vec<u8>>> {
        let mut c = self.cache.lock().unwrap();
        let i = c.iter().position(|e| e.0 == k)?;
        let e = c.remove(i);
        let b = e.1.clone();
        c.push(e);
        Some(b)
    }

    fn fragment(&self, k: usize) -> anyhow::Result<Arc<Vec<u8>>> {
        if let Some(b) = self.cached(k) { return Ok(b); }
        let mut s = self.session.lock().unwrap();
        if let Some(b) = self.cached(k) { return Ok(b); }
        let t = Instant::now();
        let b = Arc::new(s.render(k)?);
        log::debug!("fragment {k} rendered in {} ms", t.elapsed().as_millis());
        let mut c = self.cache.lock().unwrap();
        c.push((k, b.clone()));
        while c.len() > self.cache_cap { c.remove(0); }
        Ok(b)
    }

    /// Renders fragment k in the background unless something is already doing so.
    fn prefetch(self: &Arc<Self>, k: usize) {
        if k >= self.plan.fragments.len() || self.cached(k).is_some() { return; }
        if self.prefetching.swap(true, Ordering::SeqCst) { return; }
        let e = self.clone();
        std::thread::spawn(move || {
            if let Err(err) = e.fragment(k) { log::debug!("prefetch of fragment {k} failed: {err:#}"); }
            e.prefetching.store(false, Ordering::SeqCst);
        });
    }
}

/// The response body: header bytes, then fragments rendered as the client reads.
struct Body { entry: Arc<Entry>, pos: u64, end: u64, current: Option<(usize, Arc<Vec<u8>>)> }

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.end || buf.is_empty() { return Ok(0); }
        let plan = &self.entry.plan;
        let want = ((self.end - self.pos) as usize).min(buf.len());
        let hl = plan.header_len();
        let n = if self.pos < hl {
            let init = plan.init.bytes.len() as u64;
            let (src, at) = if self.pos < init { (&plan.init.bytes, self.pos) } else { (&plan.sidx, self.pos - init) };
            let n = want.min(src.len() - at as usize);
            buf[..n].copy_from_slice(&src[at as usize..at as usize + n]);
            n
        } else {
            let k = plan.fragment_at(self.pos).ok_or_else(|| std::io::Error::other("position past the end"))?;
            if self.current.as_ref().map(|c| c.0) != Some(k) {
                let b = self.entry.fragment(k).map_err(|e| { log::error!("fragment {k}: {e:#}"); std::io::Error::other(format!("{e:#}")) })?;
                self.current = Some((k, b));
                self.entry.prefetch(k + 1);
            }
            let f = &plan.fragments[k];
            let b = &self.current.as_ref().unwrap().1;
            let at = (self.pos - f.offset) as usize;
            let n = want.min(b.len() - at);
            buf[..n].copy_from_slice(&b[at..at + n]);
            n
        };
        self.pos += n as u64;
        *self.entry.last_used.lock().unwrap() = Instant::now();
        Ok(n)
    }
}

struct State {
    cfg: Config,
    entries: Mutex<HashMap<Key, Arc<Entry>>>,
    opening: Mutex<()>,
    subs: crate::subserve::Subs,
}

fn header(k: &str, v: &str) -> Header { Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap() }

fn text(status: u16, msg: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(format!("{msg}\n")).with_status_code(StatusCode(status))
        .with_header(header("Content-Type", "text/plain; charset=utf-8"))
}

fn json(v: serde_json::Value) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(v.to_string()).with_header(header("Content-Type", "application/json"))
}

pub fn identity(base_url: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "service": "canopy-sar",
        "description": "Canopy+ Spatial Audio renderer",
        "version": env!("CARGO_PKG_VERSION"),
        "ffmpeg": crate::ffi::version_string(),
        "truehd": crate::render::truehd::TrueHDDecoder::version(),
        "dsp": crate::render::vdsp::BACKEND,
        "baseURL": base_url,
        "render": "/v1/render.mp4",
        "layouts": ["7.1.4", "9.1.6"],
        "codecs": ["truehd", "dtsx"],
        "output": { "container": "mp4 (fragmented, sidx)", "codec": "pcm_s24le", "sampleRate": 48000 },
    })
}

pub fn serve(cfg: Config) -> anyhow::Result<()> {
    let server = match Server::http(&cfg.listen) {
        Ok(s) => s,
        Err(e) => {
            let port = cfg.listen.rsplit(':').next().unwrap_or("?").to_string();
            if e.downcast_ref::<std::io::Error>().map(|io| io.kind() == std::io::ErrorKind::AddrInUse).unwrap_or(false) {
                log::error!("port {port} is in use: cannot listen on {}. Choose another port with --listen (not 32401, 32600 or 32410-32414, which Plex uses).", cfg.listen);
            } else {
                log::error!("cannot listen on {}: {e}", cfg.listen);
            }
            bail!("cannot listen on {}", cfg.listen);
        }
    };
    if cfg.allow_hosts.is_empty() {
        log::warn!("no --allow-host given: any media server URL a client sends will be fetched");
    }
    log::info!("canopy-sar {} listening on {}{}", env!("CARGO_PKG_VERSION"), cfg.listen,
        cfg.base_url.as_deref().map(|b| format!(" (base URL {b})")).unwrap_or_default());
    let threads = cfg.threads.max(1);
    let subs = crate::subserve::Subs::new(cfg.subtitle_cache_bytes, cfg.subtitle_dir.clone());
    let state = Arc::new(State { cfg, entries: Mutex::new(HashMap::new()), opening: Mutex::new(()), subs });
    let server = Arc::new(server);
    {
        let st = state.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(30));
            let idle = st.cfg.idle;
            st.entries.lock().unwrap().retain(|_, e| Arc::strong_count(e) > 1 || e.last_used.lock().unwrap().elapsed() < idle);
        });
    }
    let mut handles = Vec::new();
    for _ in 0..threads {
        let (server, state) = (server.clone(), state.clone());
        handles.push(std::thread::spawn(move || {
            for req in server.incoming_requests() {
                let st = state.clone();
                // Each request gets its own thread: bodies render while they stream.
                std::thread::spawn(move || handle(&st, req));
            }
        }));
    }
    for h in handles { let _ = h.join(); }
    Ok(())
}

fn handle(st: &State, req: Request) {
    let url = req.url().to_string();
    let path = url.split('?').next().unwrap_or("").to_string();
    let method = req.method().clone();
    let result = match (&method, path.as_str()) {
        (Method::Get, "/healthz") => req.respond(text(200, "ok")),
        (Method::Get, "/v1/identity") | (Method::Get, "/") => req.respond(json(identity(st.cfg.base_url.as_deref()))),
        (Method::Get | Method::Head, "/v1/render.mp4") => render(st, req, &url),
        (Method::Get | Method::Head, "/v1/subtitle") => subtitle(st, req, &url),
        _ => req.respond(text(404, "not found")),
    };
    if let Err(e) = result { log::debug!("response for {path} ended early: {e}"); }
}

struct Params { src: String, audio: usize, layout: Layout }

fn query(url: &str) -> Result<HashMap<String, String>, String> {
    let u = url::Url::parse(&format!("http://local{url}")).map_err(|e| e.to_string())?;
    Ok(u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect())
}

fn params(st: &State, url: &str) -> Result<Params, String> {
    let q = query(url)?;
    let src = source_param(st, &q)?;
    let audio = q.get("audio").ok_or("audio=<stream index> is required")?.parse().map_err(|_| "audio must be a stream index")?;
    let layout = match q.get("layout").map(|s| s.as_str()).unwrap_or("7.1.4") {
        "7.1.4" => Layout::L714, "9.1.6" => Layout::L916, other => return Err(format!("layout {other}: 7.1.4 or 9.1.6")),
    };
    Ok(Params { src, audio, layout })
}

/// The source URL from src=, or server= and part=, checked against --allow-host.
fn source_param(st: &State, q: &HashMap<String, String>) -> Result<String, String> {
    let src = match (q.get("src"), q.get("server"), q.get("part")) {
        (Some(s), _, _) => s.clone(),
        (None, Some(base), Some(part)) => format!("{}/{}", base.trim_end_matches('/'), part.trim_start_matches('/')),
        _ => return Err("give src=<part URL>, or server=<base URL> and part=<part key>".into()),
    };
    let su = url::Url::parse(&src).map_err(|e| format!("src: {e}"))?;
    if su.scheme() != "http" && su.scheme() != "https" { return Err("src must be http or https".into()); }
    let host = su.host_str().unwrap_or("").to_ascii_lowercase();
    if !st.cfg.allow_hosts.is_empty() && !st.cfg.allow_hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)
        || (h.starts_with('.') && host.ends_with(&h.to_ascii_lowercase()))) {
        return Err(format!("host {host} is not allowed (--allow-host)"));
    }
    Ok(src)
}

fn token_of(req: &Request) -> Option<String> {
    req.headers().iter().find(|h| h.field.equiv("X-Plex-Token")).map(|h| h.value.as_str().to_string()).filter(|t| !t.is_empty())
}

fn open(st: &State, key: &Key, token: Option<String>) -> anyhow::Result<Arc<Entry>> {
    if let Some(e) = st.entries.lock().unwrap().get(key).cloned() {
        e.shared.authorize(token)?;
        return Ok(e);
    }
    let _g = st.opening.lock().unwrap();
    if let Some(e) = st.entries.lock().unwrap().get(key).cloned() { e.shared.authorize(token)?; return Ok(e); }
    let t = Instant::now();
    let shared = Shared::open(&key.src, token)?;
    let session = Session::open(Box::new(HttpSource { shared: shared.clone() }), key.audio, key.layout)?;
    let plan = session.plan.clone();
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (env!("CARGO_PKG_VERSION"), redact(&key.src), key.audio, key.layout.name(), shared.size(), plan.total_size).hash(&mut h);
    let etag = format!("\"{:016x}\"", h.finish());
    log::info!("opened {} audio {} ({}) as {}: {} fragments, {} bytes, in {} ms", redact(&key.src), key.audio,
        session.codec.name(), key.layout.name(), plan.fragments.len(), plan.total_size, t.elapsed().as_millis());
    let e = Arc::new(Entry { plan, shared, session: Mutex::new(session), cache: Mutex::new(Vec::new()),
        cache_cap: st.cfg.fragment_cache.max(2), prefetching: AtomicBool::new(false), last_used: Mutex::new(Instant::now()), etag });
    st.entries.lock().unwrap().insert(key.clone(), e.clone());
    Ok(e)
}

/// One `bytes=` range: (first, last) inclusive, or None for the whole file.
fn parse_range(v: &str, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = v.trim().strip_prefix("bytes=") else { return Ok(None) };
    let first = spec.split(',').next().unwrap_or("").trim();
    let (a, b) = first.split_once('-').ok_or(())?;
    let r = if a.is_empty() {
        let n: u64 = b.parse().map_err(|_| ())?;
        if n == 0 { return Err(()); }
        (size.saturating_sub(n), size - 1)
    } else {
        let a: u64 = a.parse().map_err(|_| ())?;
        let b: u64 = if b.is_empty() { size - 1 } else { b.parse::<u64>().map_err(|_| ())?.min(size - 1) };
        (a, b)
    };
    if r.0 >= size || r.0 > r.1 { return Err(()); }
    Ok(Some(r))
}

fn subtitle(st: &State, req: Request, url: &str) -> std::io::Result<()> {
    let q = match query(url) { Ok(q) => q, Err(e) => return req.respond(text(400, &e)) };
    let src = match source_param(st, &q) { Ok(s) => s, Err(e) => return req.respond(text(400, &e)) };
    let Some(Ok(stream)) = q.get("stream").map(|s| s.parse::<usize>()) else { return req.respond(text(400, "stream=<stream index> is required")) };
    let format = match q.get("format").map(|f| crate::subtitle::Format::parse(f)) {
        None => None, Some(Some(f)) => Some(f), Some(None) => return req.respond(text(400, "format: sup, srt, ass or vtt")),
    };
    let token = token_of(&req);
    let built = match st.subs.get(&src, stream, format, token) {
        Ok(crate::subserve::Outcome::Ready(b)) => b,
        Ok(crate::subserve::Outcome::Scanning(msg)) => {
            return req.respond(text(503, &msg).with_header(header("Retry-After", "30")));
        }
        Ok(crate::subserve::Outcome::ScanFailed(msg)) => return req.respond(text(502, &msg)),
        Err(e) => {
            let status = if e.downcast_ref::<Unauthorized>().is_some() { 401 }
                else if e.downcast_ref::<crate::subtitle::Unsupported>().is_some() { 422 }
                else if e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some() || c.to_string().starts_with("reading ")) { 502 }
                else { 422 };
            log::warn!("{} subtitle stream {stream}: {e:#}", redact(&src));
            return req.respond(text(status, &format!("{e:#}")));
        }
    };
    let size = built.bytes.len() as u64;
    let range = req.headers().iter().find(|h| h.field.equiv("Range")).map(|h| h.value.as_str().to_string());
    let (status, first, last) = if size == 0 { (200, 0, 0) } else { match range.as_deref().map(|r| parse_range(r, size)) {
        None | Some(Ok(None)) => (200, 0, size - 1),
        Some(Ok(Some((a, b)))) => (206, a, b),
        Some(Err(())) => return req.respond(text(416, "range not satisfiable").with_header(header("Content-Range", &format!("bytes */{size}")))),
    } };
    let body = if size == 0 { Vec::new() } else { built.bytes[first as usize..=last as usize].to_vec() };
    let len = body.len();
    let mut r = Response::new(StatusCode(status), Vec::new(), std::io::Cursor::new(body), Some(len), None).with_chunked_threshold(usize::MAX)
        .with_header(header("Content-Type", built.format.content_type()))
        .with_header(header("Accept-Ranges", "bytes"))
        .with_header(header("ETag", &built.etag))
        .with_header(header("Cache-Control", "no-store"))
        .with_header(header("Content-Disposition", &format!("inline; filename=\"stream{stream}.{}\"", built.format.name())));
    if status == 206 { r = r.with_header(header("Content-Range", &format!("bytes {first}-{last}/{size}"))); }
    req.respond(r)
}

fn render(st: &State, req: Request, url: &str) -> std::io::Result<()> {
    let p = match params(st, url) { Ok(p) => p, Err(e) => return req.respond(text(400, &e)) };
    let token = token_of(&req);
    let key = Key { src: p.src, audio: p.audio, layout: p.layout };
    let entry = match open(st, &key, token) {
        Ok(e) => e,
        Err(e) => {
            let status = if e.downcast_ref::<Unauthorized>().is_some() || e.chain().any(|c| c.to_string().contains("refused the token")) { 401 }
                else if e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some() || c.to_string().starts_with("reading ")) { 502 }
                else { 422 };
            log::warn!("{} audio {}: {e:#}", redact(&key.src), key.audio);
            return req.respond(text(status, &format!("{e:#}")));
        }
    };
    let size = entry.plan.total_size;
    let range = req.headers().iter().find(|h| h.field.equiv("Range")).map(|h| h.value.as_str().to_string());
    let (status, first, last) = match range.as_deref().map(|r| parse_range(r, size)) {
        None | Some(Ok(None)) => (200, 0, size - 1),
        Some(Ok(Some((a, b)))) => (206, a, b),
        Some(Err(())) => {
            return req.respond(text(416, "range not satisfiable").with_header(header("Content-Range", &format!("bytes */{size}"))));
        }
    };
    log::debug!("{:?} {} audio {} {} bytes {first}-{last}", req.method(), redact(&key.src), key.audio, key.layout.name());
    let len = last - first + 1;
    let mut headers = vec![
        header("Content-Type", "video/mp4"),
        header("Accept-Ranges", "bytes"),
        header("ETag", &entry.etag),
        header("Cache-Control", "no-store"),
    ];
    if status == 206 { headers.push(header("Content-Range", &format!("bytes {first}-{last}/{size}"))); }
    let body = Body { entry, pos: first, end: last + 1, current: None };
    req.respond(Response::new(StatusCode(status), headers, body, Some(len as usize), None).with_chunked_threshold(usize::MAX))
}
