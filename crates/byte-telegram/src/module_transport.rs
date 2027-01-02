//! Narrow transport for trusted callers. All Telegram resources are bound to Saved Messages.
use grammers_client::{
    Client, InvocationError,
    client::DownloadIter,
    media::{Downloadable, Media, Photo, PhotoSize},
    message::InputMessage,
    session::types::{PeerId, PeerRef},
    tl::{
        self, Identifiable, enums,
        functions::messages::{GetHistory, SendMessage},
        types::InputPeerSelf,
    },
};
use std::{
    cell::Cell,
    io::{Cursor, Read},
    time::Duration,
};

pub const PAGE_SIZE: u8 = 8;
pub const TEXT_BYTES: usize = 480;
pub const MEDIA_CHUNK: usize = 4096;
pub const MEDIA_BYTES: usize = 8 * 1024 * 1024;
pub const TL_LAYER: u16 = 233;
const _: () = assert!(tl::LAYER as u16 == TL_LAYER);
pub const TL_HISTORY: u32 = 0x4423e6c5;
pub const TL_PEER_SELF: u32 = 0x7da07ec9;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Copy)]
pub struct HistoryQuery {
    pub before: i32,
    pub limit: u8,
}

impl HistoryQuery {
    pub fn new(before: i32, limit: u8) -> Option<Self> {
        (before >= 0 && (1..=PAGE_SIZE).contains(&limit)).then_some(Self { before, limit })
    }

    /// The whole TL object must be canonical. Only InputPeerSelf is accepted
    /// in the nested peer slot, and only the cursor and limit can be set.
    pub fn from_tl(layer: u16, bytes: &[u8]) -> Option<Self> {
        use tl::Identifiable;
        let (words, tail) = bytes.as_chunks::<4>();
        let words: &[[u8; 4]; 10] = words.try_into().ok()?;
        if !tail.is_empty() {
            return None;
        }
        let word = |index: usize| i32::from_le_bytes(words[index]);
        if layer != TL_LAYER
            || word(0) as u32 != GetHistory::CONSTRUCTOR_ID
            || word(1) as u32 != InputPeerSelf::CONSTRUCTOR_ID
            || [3, 4, 6, 7, 8, 9].into_iter().any(|index| word(index) != 0)
        {
            return None;
        }
        Self::new(word(2), u8::try_from(word(5)).ok()?)
    }

    pub fn filter(
        self,
        rows: impl IntoIterator<Item = HistoryMessage>,
        filter: HistoryFilter,
    ) -> Vec<HistoryMessage> {
        rows.into_iter()
            .filter(|row| row.id > 0 && (self.before == 0 || row.id < self.before))
            .take(self.limit.into())
            .filter(|row| match filter {
                HistoryFilter::All => true,
                HistoryFilter::Text => !row.text.is_empty(),
                HistoryFilter::Media => row.media,
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
pub enum HistoryFilter {
    All,
    Text,
    Media,
}

impl TryFrom<u8> for HistoryFilter {
    type Error = ();

    fn try_from(value: u8) -> std::result::Result<Self, ()> {
        match value {
            0 => Ok(Self::All),
            1 => Ok(Self::Text),
            2 => Ok(Self::Media),
            _ => Err(()),
        }
    }
}

#[derive(Clone)]
pub struct HistoryMessage {
    pub id: i32,
    pub text: String,
    pub media: bool,
}

impl HistoryMessage {
    pub fn new(id: i32, text: &str, media: bool) -> Self {
        Self {
            id,
            text: text[..text.floor_char_boundary(text.len().min(TEXT_BYTES))].into(),
            media,
        }
    }
}

/// A host-created adapter. The client and media references stay inside this crate.
pub struct SavedTransport {
    client: Client,
    owner: i64,
    wait: Cell<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyError {
    SourceUnavailable,
    OutcomeUnknown,
}

impl SavedTransport {
    pub fn new(client: Client, owner: i64) -> Result<Self> {
        if owner <= 0 {
            return Err("invalid Saved Messages owner".into());
        }
        Ok(Self {
            client,
            owner,
            wait: Cell::new(0),
        })
    }

    pub fn owner(&self) -> i64 {
        self.owner
    }

    pub fn take_wait(&self) -> u32 {
        self.wait.take()
    }

    fn observe_error(&self, error: &InvocationError) {
        if let InvocationError::Rpc(error) = error
            && let Some(seconds) = crate::auth::wait(
                error,
                error.caused_by.unwrap_or(SendMessage::CONSTRUCTOR_ID),
            )
        {
            self.wait.set(self.wait.get().max(seconds));
        }
    }

    pub async fn reply(&self, id: i32, random: i64, text: String) -> Result<()> {
        let request = crate::auth::reply_request(id, None, text, random);
        tokio::time::timeout(Duration::from_secs(2), self.client.invoke(&request))
            .await?
            .inspect_err(|error| self.observe_error(error))?;
        Ok(())
    }

    pub async fn open_media(&self, id: i32) -> Result<SavedMedia> {
        let (_, media) = self.media(id).await?;
        open_saved_media(&self.client, &media)
    }

    pub async fn next_media(&self, stream: &mut SavedMedia) -> Result<Option<Vec<u8>>> {
        let chunk = match &mut stream.source {
            MediaSource::Remote(download) => download
                .next()
                .await
                .inspect_err(|error| self.observe_error(error))?,
            MediaSource::Cached(cursor) => {
                let mut bytes = vec![0; MEDIA_CHUNK];
                let count = cursor.read(&mut bytes)?;
                bytes.truncate(count);
                (count > 0).then_some(bytes)
            }
        };
        stream.check_chunk(chunk.as_deref())?;
        Ok(chunk)
    }

    pub async fn history(
        &self,
        query: HistoryQuery,
        filter: HistoryFilter,
    ) -> Result<Vec<HistoryMessage>> {
        let query = HistoryQuery::new(query.before, query.limit).ok_or("invalid history query")?;
        let page = self
            .client
            .invoke(&GetHistory {
                peer: InputPeerSelf {}.into(),
                offset_id: query.before,
                offset_date: 0,
                add_offset: 0,
                limit: query.limit.into(),
                max_id: 0,
                min_id: 0,
                hash: 0,
            })
            .await?;
        let messages = match page {
            enums::messages::Messages::Messages(page) => page.messages,
            enums::messages::Messages::Slice(page) => page.messages,
            _ => return Err("unexpected Saved Messages response".into()),
        };
        if messages.len() > usize::from(query.limit) {
            return Err("oversized history page".into());
        }
        let rows = messages.into_iter().filter_map(|message| {
            let enums::Message::Message(message) = message else {
                return None;
            };
            if !matches!(message.peer_id, enums::Peer::User(peer) if peer.user_id == self.owner) {
                return None;
            }
            let media = matches!(
                message.media,
                Some(enums::MessageMedia::Photo(_) | enums::MessageMedia::Document(_))
            );
            Some(HistoryMessage::new(message.id, &message.message, media))
        });
        Ok(query.filter(rows, filter))
    }

    async fn media(&self, id: i32) -> Result<(grammers_client::message::Message, Media)> {
        if id <= 0 {
            return Err("invalid Saved Messages ID".into());
        }
        let message = self
            .client
            .get_messages_by_id(saved_lookup_peer(self.owner)?, &[id])
            .await
            .inspect_err(|error| self.observe_error(error))?
            .into_iter()
            .next()
            .flatten()
            .ok_or("Saved Messages media missing")?;
        let enums::Message::Message(raw) = &message.raw else {
            return Err("invalid Saved Messages media".into());
        };
        if raw.id != id
            || raw.noforwards
            || raw.ttl_period.is_some()
            || !matches!(&raw.peer_id, enums::Peer::User(peer) if peer.user_id == self.owner)
        {
            return Err("Saved Messages media unavailable".into());
        }
        let reusable = match &raw.media {
            Some(enums::MessageMedia::Photo(photo)) => {
                photo.ttl_seconds.is_none() && !photo.live_photo
            }
            Some(enums::MessageMedia::Document(document)) => document.ttl_seconds.is_none(),
            _ => false,
        };
        if !reusable {
            return Err("unsupported Saved Messages media".into());
        }
        let media = message
            .media()
            .filter(|media| matches!(media, Media::Photo(_) | Media::Document(_)))
            .ok_or("unsupported Saved Messages media")?;
        Ok((message, media))
    }

    /// Copies supported media on Telegram using the existing server file reference.
    /// Once the send begins an error is indeterminate and must not be retried automatically.
    pub async fn copy_media(&self, id: i32) -> std::result::Result<i32, CopyError> {
        let (message, media) = self
            .media(id)
            .await
            .map_err(|_| CopyError::SourceUnavailable)?;
        let input = InputMessage::new().text(message.text()).copy_media(&media);
        let sent = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            self.client.send_message(InputPeerSelf {}, input),
        )
        .await
        .map_err(|_| CopyError::OutcomeUnknown)?
        .map_err(|error| {
            self.observe_error(&error);
            CopyError::OutcomeUnknown
        })?;
        (sent.id() > 0)
            .then_some(sent.id())
            .ok_or(CopyError::OutcomeUnknown)
    }

    /// The sink must finish a chunk before the next request.
    pub async fn download(
        &self,
        id: i32,
        mut sink: impl AsyncFnMut(Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let mut download = self.open_media(id).await?;
        let mut total = 0;
        while let Some(chunk) = self.next_media(&mut download).await? {
            total += chunk.len();
            if chunk.len() > MEDIA_CHUNK || total > MEDIA_BYTES {
                return Err("media download exceeds its limit".into());
            }
            sink(chunk).await?;
        }
        Ok(())
    }
}

pub struct SavedMedia {
    source: MediaSource,
    remaining: Option<usize>,
}

enum MediaSource {
    Remote(DownloadIter),
    Cached(Cursor<Vec<u8>>),
}

impl SavedMedia {
    fn check_chunk(&mut self, chunk: Option<&[u8]>) -> Result<()> {
        let length = chunk.map_or(0, <[u8]>::len);
        if length > MEDIA_CHUNK || (chunk.is_some() && length == 0) {
            return Err("invalid media chunk size".into());
        }
        if let Some(remaining) = &mut self.remaining {
            if length != (*remaining).min(MEDIA_CHUNK) {
                return Err("photo transfer size mismatch".into());
            }
            *remaining -= length;
        }
        Ok(())
    }
}

struct PhotoDownload {
    thumb: PhotoSize,
    dc: Option<i32>,
}

impl PhotoDownload {
    fn select(photo: &Photo) -> Option<Self> {
        // Grammers' default can turn a larger stripped preview into an invalid file request.
        let (_, _, thumb) =
            photo
                .thumbs()
                .into_iter()
                .filter_map(|thumb| {
                    let (width, height) = match &thumb {
                        PhotoSize::Size(size) => (size.width, size.height),
                        PhotoSize::Cached(size) => (size.width, size.height),
                        PhotoSize::Progressive(size) => (size.width, size.height),
                        _ => return None,
                    };
                    let bytes = thumb.size();
                    (width > 0 && height > 0 && (1..=i32::MAX as usize).contains(&bytes))
                        .then_some((i64::from(width) * i64::from(height), bytes, thumb))
                })
                .max_by_key(|(area, bytes, _)| (*area, *bytes))?;
        Some(Self {
            thumb,
            dc: photo.dc_id(),
        })
    }
}

impl Downloadable for PhotoDownload {
    fn to_raw_input_location(&self) -> Option<enums::InputFileLocation> {
        self.thumb.to_raw_input_location()
    }

    fn size(&self) -> Option<usize> {
        Some(self.thumb.size())
    }

    fn dc_id(&self) -> Option<i32> {
        self.dc
    }
}

fn open_saved_media(client: &Client, media: &Media) -> Result<SavedMedia> {
    let (source, remaining) = if let Media::Photo(photo) = media {
        let selected = PhotoDownload::select(photo).ok_or("photo has no downloadable size")?;
        let bytes = selected.thumb.size();
        if bytes > MEDIA_BYTES {
            return Err("photo exceeds media size limit".into());
        }
        let source = match selected.thumb {
            PhotoSize::Cached(size) => MediaSource::Cached(Cursor::new(size.bytes)),
            _ => MediaSource::Remote(
                client
                    .iter_download(&selected)
                    .chunk_size(MEDIA_CHUNK as i32),
            ),
        };
        (source, Some(bytes))
    } else {
        (
            MediaSource::Remote(client.iter_download(media).chunk_size(MEDIA_CHUNK as i32)),
            None,
        )
    };
    Ok(SavedMedia { source, remaining })
}

// The high-level GetMessages helper compares the returned peer against this ID.
fn saved_lookup_peer(owner: i64) -> Result<PeerRef> {
    let id = PeerId::user(owner).ok_or("invalid Saved Messages owner")?;
    Ok(PeerRef {
        id,
        auth: Default::default(),
    })
}

#[cfg(all(test, byte_local_tests))]
#[path = "../tests/unit/module_transport.rs"]
mod tests;
