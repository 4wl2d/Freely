//! Offline packaging check. Neither role loads preferences, opens Keychain,
//! starts a meeting or accepts an operation from the calling process.
use super::{denied, settings_can_use_plan, PlanChild, PlanParent};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const FLAG: &str = "--verify-plan-helpers";

pub fn host() -> io::Result<()> {
    PlanChild::panel()?;
    let session = PlanChild::session()?;
    let (mut channel, endpoint) = UnixStream::pair()?;
    let mut child = Command::new(session.executable())
        .arg(FLAG)
        .stdin(Stdio::from(OwnedFd::from(endpoint)))
        .stdout(Stdio::null())
        .spawn()?;
    // Keep the exact child alive for the same dynamic check as a meeting.
    let result = session
        .verify(child.id())
        .and_then(|()| channel.write_all(&[1]));
    // Keep our endpoint open until the child has checked getpeername(2).
    // On macOS, closing the last peer early makes that check return EINVAL.
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err(denied());
    }
    println!("Verified ChatGPT plan helpers");
    Ok(())
}

pub fn session() -> io::Result<()> {
    let (parent, mut channel) =
        PlanParent::authenticate(io::stdin().as_fd().try_clone_to_owned()?)?;
    channel.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut challenge = [0];
    channel.read_exact(&mut challenge)?;
    if challenge != [1] || !settings_can_use_plan() {
        return Err(denied());
    }
    parent.check_current()
}
