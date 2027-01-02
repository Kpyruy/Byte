use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, UCred, recvmsg, sendmsg,
};
use std::{
    io::{self, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

pub(crate) struct Packet {
    pub(crate) text: String,
    pub(crate) peer: UCred,
    pub(crate) fds: Vec<OwnedFd>,
}

pub(crate) fn recv(fd: impl AsFd) -> io::Result<Option<Packet>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "worker control packet invalid");
    let mut bytes = [0; 320];
    let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmCredentials(1), ScmRights(3))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut control);
    let received = recvmsg(
        fd,
        &mut [IoSliceMut::new(&mut bytes)],
        &mut ancillary,
        RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
    )?;
    if received
        .flags
        .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
    {
        return Err(bad());
    }
    if received.bytes == 0 {
        return Ok(None);
    }
    let mut peer = None;
    let mut rights = None;
    for message in ancillary.drain() {
        match message {
            RecvAncillaryMessage::ScmCredentials(cred) if peer.is_none() => peer = Some(cred),
            RecvAncillaryMessage::ScmRights(fds) if rights.is_none() => {
                rights = Some(fds.collect())
            }
            _ => return Err(bad()),
        }
    }
    Ok(Some(Packet {
        text: std::str::from_utf8(&bytes[..received.bytes])
            .map_err(|_| bad())?
            .to_owned(),
        peer: peer.ok_or_else(bad)?,
        fds: rights.unwrap_or_default(),
    }))
}

pub(crate) fn send(fd: impl AsFd, text: &str, fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    let mut bytes = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut ancillary = SendAncillaryBuffer::new(&mut bytes);
    if !fds.is_empty() && !ancillary.push(SendAncillaryMessage::ScmRights(fds)) {
        return Err(io::Error::other("worker control rights did not fit"));
    }
    if sendmsg(
        fd,
        &[IoSlice::new(text.as_bytes())],
        &mut ancillary,
        SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
    )? != text.len()
    {
        return Err(io::Error::other("worker control send incomplete"));
    }
    Ok(())
}
