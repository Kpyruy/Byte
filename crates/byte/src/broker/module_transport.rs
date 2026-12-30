use byte_protocol::host_abi as wire;
use byte_telegram::module_transport::{
    CopyError, HistoryFilter, HistoryMessage, HistoryQuery, SavedTransport,
};
use std::future::Future;

/// The host selects a session and chat before constructing this transport.
pub trait Transport {
    fn history(
        &self,
        query: HistoryQuery,
        filter: HistoryFilter,
    ) -> impl Future<Output = Result<Vec<HistoryMessage>, u8>>;
    fn copy(&mut self, id: i32) -> impl Future<Output = Result<i32, u8>>;
    fn download(&self, id: i32) -> impl Future<Output = Result<usize, u8>>;
}

impl Transport for SavedTransport {
    async fn history(
        &self,
        query: HistoryQuery,
        filter: HistoryFilter,
    ) -> Result<Vec<HistoryMessage>, u8> {
        SavedTransport::history(self, query, filter)
            .await
            .map_err(|_| wire::FAILED)
    }

    async fn copy(&mut self, id: i32) -> Result<i32, u8> {
        self.copy_media(id).await.map_err(|error| match error {
            CopyError::SourceUnavailable => wire::FAILED,
            CopyError::OutcomeUnknown => wire::OUTCOME_UNKNOWN,
        })
    }

    async fn download(&self, id: i32) -> Result<usize, u8> {
        super::transfer::download(self, id).await
    }
}

pub async fn request(
    transport: &mut impl Transport,
    right: impl FnOnce(u8) -> bool,
    op: u8,
    bytes: &[u8],
) -> Result<Vec<u8>, u8> {
    let required = match op {
        wire::HISTORY => wire::RIGHT_HISTORY,
        wire::TL => wire::RIGHT_TL,
        wire::COPY | wire::DOWNLOAD => wire::RIGHT_COPY,
        _ => return Err(wire::INVALID),
    };
    if !right(required) {
        return Err(wire::DENIED);
    }
    let (query, filter) = match op {
        wire::HISTORY => {
            let [a, b, c, d, limit, filter] = *bytes else {
                return Err(wire::INVALID);
            };
            (
                HistoryQuery::new(i32::from_le_bytes([a, b, c, d]), limit).ok_or(wire::INVALID)?,
                filter.try_into().map_err(|_| wire::INVALID)?,
            )
        }
        wire::TL => {
            let (layer, body) = bytes.split_first_chunk::<2>().ok_or(wire::INVALID)?;
            (
                HistoryQuery::from_tl(u16::from_le_bytes(*layer), body).ok_or(wire::INVALID)?,
                HistoryFilter::All,
            )
        }
        wire::COPY | wire::DOWNLOAD => {
            let id = i32::from_le_bytes(bytes.try_into().map_err(|_| wire::INVALID)?);
            if id <= 0 {
                return Err(wire::INVALID);
            }
            return if op == wire::COPY {
                transport.copy(id).await.map(|id| id.to_le_bytes().to_vec())
            } else {
                transport
                    .download(id)
                    .await
                    .map(|size| (size as u32).to_le_bytes().to_vec())
            };
        }
        _ => return Err(wire::INVALID),
    };
    let messages = transport.history(query, filter).await?;
    if messages.len() > usize::from(query.limit) {
        return Err(wire::LIMIT);
    }
    let mut bytes = Vec::new();
    for row in messages {
        if row.text.len() > byte_telegram::module_transport::TEXT_BYTES {
            return Err(wire::LIMIT);
        }
        bytes.extend(row.id.to_le_bytes());
        bytes.push(u8::from(row.media));
        bytes.extend((row.text.len() as u16).to_le_bytes());
        bytes.extend(row.text.as_bytes());
    }
    Ok(bytes)
}
