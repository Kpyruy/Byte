use super::Result;
use rusqlite::Connection;
use std::{
    sync::mpsc::{self, SyncSender},
    thread::{self, JoinHandle},
};

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

pub struct Storage {
    sender: Option<SyncSender<Job>>,
    worker: Option<JoinHandle<rusqlite::Result<()>>>,
}

impl Storage {
    pub(super) fn start_writer(mut db: Connection, capacity: usize) -> Result<Self> {
        let (sender, jobs) = mpsc::sync_channel::<Job>(capacity);
        let worker = thread::Builder::new()
            .name("byte-storage".into())
            .spawn(move || {
                for job in jobs {
                    job(&mut db);
                }
                db.close().map_err(|(_, err)| err)
            })?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
        })
    }

    pub(super) fn call<T, E>(
        &self,
        work: impl FnOnce(&mut Connection) -> std::result::Result<T, E> + Send + 'static,
    ) -> std::result::Result<T, E>
    where
        T: Send + 'static,
        E: Send + From<&'static str> + 'static,
    {
        let (reply, ack) = mpsc::sync_channel(1);
        self.sender
            .as_ref()
            .ok_or("storage closed")?
            .send(Box::new(move |db| {
                let _ = reply.send(work(db));
            }))
            .map_err(|_| "storage worker stopped")?;
        ack.recv().map_err(|_| "storage outcome unknown")?
    }

    pub(super) fn shutdown(&mut self) -> Result<()> {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| "storage worker panicked")??;
        }
        Ok(())
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        if self.shutdown().is_err() {
            eprintln!("Byte error: storage shutdown failed");
        }
    }
}
