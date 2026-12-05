//! A source read from an HTTP server (Plex) with range requests, through a block cache shared by
//! every handle on the same URL. The Plex token is sent as the X-Plex-Token header; it lives in
//! memory only, is replaced by the latest request's token, and never reaches a log.

use super::io::ByteSource;
use anyhow::{bail, Context};
use std::collections::HashMap;
use std::io::Read;
use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex, RwLock};

const BLOCK: u64 = 2 << 20;
const CACHE_BLOCKS: usize = 48;
const READ_AHEAD: u64 = 3;

pub struct Shared {
    url: String,
    token: RwLock<Option<String>>,
    size: u64,
    agent: ureq::Agent,
    cache: Mutex<Cache>,
    /// Hashes of tokens the media server accepted for this URL.
    verified: Mutex<Vec<u64>>,
    /// Blocks being fetched, and a signal when one lands.
    inflight: Mutex<HashSet<u64>>,
    landed: Condvar,
}

#[derive(Default)]
struct Cache { blocks: HashMap<u64, Arc<Vec<u8>>>, order: Vec<u64> }

impl Cache {
    fn get(&mut self, i: u64) -> Option<Arc<Vec<u8>>> {
        let b = self.blocks.get(&i).cloned()?;
        if let Some(p) = self.order.iter().position(|&x| x == i) { self.order.remove(p); }
        self.order.push(i);
        Some(b)
    }
    fn put(&mut self, i: u64, b: Arc<Vec<u8>>) {
        if self.blocks.insert(i, b).is_none() { self.order.push(i); }
        while self.order.len() > CACHE_BLOCKS { let old = self.order.remove(0); self.blocks.remove(&old); }
    }
}

/// Upstream answered 401/403: the token is missing or wrong.
#[derive(Debug)]
pub struct Unauthorized;
impl std::fmt::Display for Unauthorized { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "the media server refused the token") } }
impl std::error::Error for Unauthorized {}

/// The URL with any X-Plex-Token query parameter masked, for logs and errors.
pub fn redact(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) => {
            let pairs: Vec<(String, String)> = u.query_pairs().map(|(k, v)| {
                let v = if k.eq_ignore_ascii_case("x-plex-token") { "REDACTED".to_string() } else { v.into_owned() };
                (k.into_owned(), v)
            }).collect();
            if pairs.is_empty() { u.set_query(None); } else { u.query_pairs_mut().clear().extend_pairs(pairs); }
            u.to_string()
        }
        Err(_) => "<unparsable url>".into(),
    }
}

impl Shared {
    pub fn open(url: &str, token: Option<String>) -> anyhow::Result<Arc<Shared>> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(std::time::Duration::from_secs(10)))
            .timeout_recv_body(Some(std::time::Duration::from_secs(60)))
            .build().into();
        let s = Shared { url: url.to_string(), token: RwLock::new(token), size: 0, agent, cache: Mutex::new(Cache::default()), verified: Mutex::new(Vec::new()), inflight: Mutex::new(HashSet::new()), landed: Condvar::new() };
        let (_, total) = s.fetch_with(0, 0, s.token.read().unwrap().clone().as_deref())?;
        s.verified.lock().unwrap().push(token_hash(s.token.read().unwrap().as_deref()));
        let size = total.context("the media server did not report the file size (no range support?)")?;
        Ok(Arc::new(Shared { size, ..s }))
    }

    /// Checks a request's token with the media server (once per token) and makes it the one
    /// reads use. A request may only reach an open output with a token the server accepts.
    pub fn authorize(&self, token: Option<String>) -> anyhow::Result<()> {
        let h = token_hash(token.as_deref());
        if !self.verified.lock().unwrap().contains(&h) {
            self.fetch_with(0, 0, token.as_deref())?;
            self.verified.lock().unwrap().push(h);
        }
        if token.is_some() { *self.token.write().unwrap() = token; }
        Ok(())
    }

    pub fn size(&self) -> u64 { self.size }

    /// Bytes [from, from + len), uncached.
    pub fn read_range(&self, from: u64, len: usize) -> anyhow::Result<Vec<u8>> {
        if len == 0 || from >= self.size { return Ok(Vec::new()); }
        let to = (from + len as u64).min(self.size) - 1;
        Ok(self.fetch(from, to)?.0)
    }

    /// Bytes [from, to] and the total size from Content-Range.
    fn fetch(&self, from: u64, to: u64) -> anyhow::Result<(Vec<u8>, Option<u64>)> {
        let token = self.token.read().unwrap().clone();
        self.fetch_with(from, to, token.as_deref())
    }

    fn fetch_with(&self, from: u64, to: u64, token: Option<&str>) -> anyhow::Result<(Vec<u8>, Option<u64>)> {
        let mut last_err = None;
        for attempt in 0..3 {
            if attempt > 0 { std::thread::sleep(std::time::Duration::from_millis(250 * attempt)); }
            let mut req = self.agent.get(&self.url).header("Range", &format!("bytes={from}-{to}"))
                .header("Accept", "*/*");
            if let Some(t) = token { req = req.header("X-Plex-Token", t); }
            let mut resp = match req.call() { Ok(r) => r, Err(e) => { last_err = Some(anyhow::anyhow!("{e}")); continue; } };
            let status = resp.status().as_u16();
            if status == 401 || status == 403 { return Err(Unauthorized.into()); }
            if status != 206 && status != 200 { last_err = Some(anyhow::anyhow!("HTTP {status}")); if status < 500 { break; } continue; }
            let total = resp.headers().get("content-range").and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next()).and_then(|v| v.parse::<u64>().ok());
            let want = (to - from + 1) as usize;
            let mut body = Vec::with_capacity(want);
            let r = resp.body_mut().as_reader().take(want as u64).read_to_end(&mut body);
            if let Err(e) = r { last_err = Some(e.into()); continue; }
            if status == 200 && from > 0 { bail!("the media server ignored the range request"); }
            return Ok((body, total));
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("request failed")).context(format!("reading {}", redact(&self.url))))
    }

    /// Block i, read ahead by READ_AHEAD blocks on background threads.
    fn block(self: &Arc<Self>, i: u64) -> std::io::Result<Arc<Vec<u8>>> {
        let last = (self.size.max(1) - 1) / BLOCK;
        for j in i + 1..=(i + READ_AHEAD).min(last) {
            if self.cache.lock().unwrap().blocks.contains_key(&j) { continue; }
            if !self.inflight.lock().unwrap().insert(j) { continue; }
            let me = self.clone();
            std::thread::spawn(move || { let _ = me.load(j); });
        }
        loop {
            if let Some(b) = self.cache.lock().unwrap().get(i) { return Ok(b); }
            let mut inf = self.inflight.lock().unwrap();
            if inf.contains(&i) {
                let (g, _) = self.landed.wait_timeout(inf, std::time::Duration::from_millis(200)).unwrap();
                drop(g);
                continue;
            }
            inf.insert(i);
            drop(inf);
            return self.load(i);
        }
    }

    /// Fetches block i (marked in flight by the caller) into the cache.
    fn load(&self, i: u64) -> std::io::Result<Arc<Vec<u8>>> {
        let r = self.fetch_block(i);
        self.inflight.lock().unwrap().remove(&i);
        self.landed.notify_all();
        r
    }

    fn fetch_block(&self, i: u64) -> std::io::Result<Arc<Vec<u8>>> {
        let from = i * BLOCK;
        let to = (from + BLOCK).min(self.size) - 1;
        let t = std::time::Instant::now();
        let (b, _) = self.fetch(from, to).map_err(|e| std::io::Error::other(format!("{e:#}")))?;
        log::trace!("block {i} ({} bytes) in {} ms", b.len(), t.elapsed().as_millis());
        let b = Arc::new(b);
        self.cache.lock().unwrap().put(i, b.clone());
        Ok(b)
    }
}

fn token_hash(t: Option<&str>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}

pub struct HttpSource { pub shared: Arc<Shared> }

impl ByteSource for HttpSource {
    fn size(&self) -> u64 { self.shared.size }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.shared.size || buf.is_empty() { return Ok(0); }
        let i = offset / BLOCK;
        let b = self.shared.block(i)?;
        let at = (offset - i * BLOCK) as usize;
        if at >= b.len() { return Ok(0); }
        let n = buf.len().min(b.len() - at);
        buf[..n].copy_from_slice(&b[at..at + n]);
        Ok(n)
    }
    fn reopen(&self) -> anyhow::Result<Box<dyn ByteSource>> { Ok(Box::new(HttpSource { shared: self.shared.clone() })) }
}
