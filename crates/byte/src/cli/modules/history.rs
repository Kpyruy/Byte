use byte::broker::{module_transport::Transport, transfer::MAX_SYNTHETIC_MEDIA};
use byte_protocol::host_abi as wire;
use byte_telegram::module_transport::{HistoryFilter, HistoryMessage, HistoryQuery, MEDIA_CHUNK};
use std::{
    collections::VecDeque,
    io::{Cursor, Read},
    sync::Arc,
};

const CAPACITY: usize = 64;

#[derive(Clone, Default)]
pub(super) struct History {
    rows: VecDeque<(HistoryMessage, Option<Arc<[u8]>>)>,
    sequence: i32,
}

impl History {
    pub(super) fn insert(&mut self, text: &str, media: Option<Arc<[u8]>>) -> Result<i32, u8> {
        if media
            .as_ref()
            .is_some_and(|media| media.len() > MAX_SYNTHETIC_MEDIA)
        {
            return Err(wire::LIMIT);
        }
        self.sequence = self.sequence.checked_add(1).ok_or(wire::LIMIT)?;
        if self.rows.len() == CAPACITY {
            self.rows.pop_back();
        }
        self.rows.push_front((
            HistoryMessage::new(self.sequence, text, media.is_some()),
            media,
        ));
        Ok(self.sequence)
    }

    pub(super) fn media_bytes(&self, id: i32) -> Option<&[u8]> {
        let (_, media) = self.rows.iter().find(|(row, _)| row.id == id)?;
        media.as_deref()
    }

    fn source(&self, id: i32) -> Option<(HistoryMessage, Arc<[u8]>)> {
        let (row, media) = self.rows.iter().find(|(row, _)| row.id == id)?;
        Some((row.clone(), media.clone()?))
    }
}

impl Transport for History {
    async fn history(
        &self,
        query: HistoryQuery,
        filter: HistoryFilter,
    ) -> Result<Vec<HistoryMessage>, u8> {
        Ok(query.filter(self.rows.iter().map(|(row, _)| row.clone()), filter))
    }

    async fn copy(&mut self, id: i32) -> Result<i32, u8> {
        let (row, media) = self.source(id).ok_or(wire::MISSING)?;
        self.insert(&row.text, Some(media))
    }

    async fn download(&self, id: i32) -> Result<usize, u8> {
        let (_, media) = self.source(id).ok_or(wire::MISSING)?;
        let mut source = Cursor::new(media);
        byte::broker::transfer::spool(async || {
            let mut chunk = vec![0; MEDIA_CHUNK];
            let length = source.read(&mut chunk).map_err(|_| wire::FAILED)?;
            chunk.truncate(length);
            Ok((length > 0).then_some(chunk))
        })
        .await
    }
}
