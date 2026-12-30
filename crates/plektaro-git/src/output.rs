// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a `git` process writes, handed on as it comes. The process ends with whoever reads it, or when it takes too
//! long: nobody can leave some behind by asking for much and going away, or by reading a byte a minute.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, ReadBuf},
    process::{Child, ChildStdout},
    sync::{OwnedSemaphorePermit, oneshot},
};

/// How long a download may take.
const LIMIT: Duration = Duration::from_secs(3600);

/// The output of a `git` process, read to its end only if the process ended well.
#[derive(Debug)]
pub struct Output {
    stdout: ChildStdout,
    /// Whether it ended well. Its other side notices when this is dropped.
    ended: oneshot::Receiver<bool>,
}

impl Output {
    /// That of `child`, which was started with a pipe for it; `permit` is given back when the process has ended.
    pub(crate) fn of(child: Child, permit: Option<OwnedSemaphorePermit>) -> Self {
        Self::within(child, permit, LIMIT)
    }

    fn within(mut child: Child, permit: Option<OwnedSemaphorePermit>, limit: Duration) -> Self {
        let stdout = child.stdout.take().expect("a pipe");
        let (mut ends, ended) = oneshot::channel();
        tokio::spawn(async move {
            let well = tokio::select! {
                status = child.wait() => status.is_ok_and(|status| status.success()),
                () = ends.closed() => false,
                () = tokio::time::sleep(limit) => false,
            };
            if !well {
                let _ = child.kill().await;
            }
            drop(permit);
            let _ = ends.send(well);
        });
        Output { stdout, ended }
    }
}

impl AsyncRead for Output {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.stdout).poll_read(context, buf))?;
        if buf.filled().len() > before || buf.remaining() == 0 || self.ended.is_terminated() {
            return Poll::Ready(Ok(()));
        }
        // The end – or what looks like it.
        match ready!(Pin::new(&mut self.ended).poll(context)) {
            Ok(true) => Poll::Ready(Ok(())),
            _ => Poll::Ready(Err(io::Error::other("git did not finish"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{process::Stdio, sync::Arc};

    use tokio::{io::AsyncReadExt, process::Command, sync::Semaphore};

    use super::*;

    fn sh(script: &str) -> Child {
        Command::new("sh").args(["-c", script]).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap()
    }

    #[tokio::test]
    async fn ends_with_its_reader_its_time_and_its_process() {
        let mut read = Vec::new();
        Output::of(sh("echo all"), None).read_to_end(&mut read).await.unwrap();
        assert_eq!(read, b"all\n");
        // What git could not finish does not look finished.
        read.clear();
        assert!(Output::of(sh("echo half; exit 1"), None).read_to_end(&mut read).await.is_err());
        assert_eq!(read, b"half\n");
        let slow = Output::within(sh("echo half; exec sleep 600"), None, Duration::from_millis(200));
        assert!({ slow }.read_to_end(&mut read).await.is_err());
        // Whoever goes away takes the process along, though it has written nothing yet.
        let places = Arc::new(Semaphore::new(1));
        let output = Output::of(sh("exec sleep 600"), Some(places.clone().try_acquire_owned().unwrap()));
        assert!(places.try_acquire().is_err());
        drop(output);
        tokio::time::timeout(Duration::from_secs(10), places.acquire()).await.expect("it ended").unwrap().forget();
    }
}
