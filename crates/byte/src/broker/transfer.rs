use byte_protocol::host_abi as wire;
use byte_telegram::module_transport::{MEDIA_BYTES, MEDIA_CHUNK, SavedTransport};
use std::io::{self, Write};

struct Spool {
    file: std::fs::File,
    total: usize,
}

impl Spool {
    fn open() -> io::Result<Self> {
        // An anonymous file closes on error, cancellation and process exit.
        Ok(Self {
            file: tempfile::tempfile()?,
            total: 0,
        })
    }

    fn chunk(&mut self, data: &[u8]) -> Result<(), u8> {
        if data.len() > MEDIA_CHUNK || data.len() > MEDIA_BYTES - self.total {
            return Err(wire::LIMIT);
        }
        self.file.write_all(data).map_err(|_| wire::FAILED)?;
        self.total += data.len();
        Ok(())
    }

    fn finish(mut self) -> Result<usize, u8> {
        self.file.flush().map_err(|_| wire::FAILED)?;
        Ok(self.total)
    }
}

pub async fn spool(
    mut source: impl AsyncFnMut() -> Result<Option<Vec<u8>>, u8>,
) -> Result<usize, u8> {
    let mut spool = Spool::open().map_err(|_| wire::FAILED)?;
    while let Some(chunk) = source().await? {
        spool.chunk(&chunk)?;
    }
    spool.finish()
}

pub(super) async fn download(telegram: &SavedTransport, id: i32) -> Result<usize, u8> {
    let mut spool = Spool::open().map_err(|_| wire::FAILED)?;
    telegram
        .download(id, async |chunk| {
            spool
                .chunk(&chunk)
                .map_err(|_| "media spool rejected a chunk".into())
        })
        .await
        .map_err(|_| wire::FAILED)?;
    spool.finish()
}
