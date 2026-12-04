//! Random-access byte sources. FFmpeg reads them through a custom AVIOContext (see `demux`).
use anyhow::Context;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub trait ByteSource: Send {
    /// Total size in bytes.
    fn size(&self) -> u64;
    /// Read up to `buf.len()` bytes at `offset`; 0 at end.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize>;
    /// A second, independent handle on the same bytes.
    fn reopen(&self) -> anyhow::Result<Box<dyn ByteSource>>;
}

pub struct FileSource { path: std::path::PathBuf, file: File, size: u64 }

impl FileSource {
    pub fn open(path: &std::path::Path) -> anyhow::Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let size = file.metadata()?.len();
        Ok(FileSource { path: path.to_owned(), file, size })
    }
}

impl ByteSource for FileSource {
    fn size(&self) -> u64 { self.size }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read(buf)
    }
    fn reopen(&self) -> anyhow::Result<Box<dyn ByteSource>> { Ok(Box::new(FileSource::open(&self.path)?)) }
}
