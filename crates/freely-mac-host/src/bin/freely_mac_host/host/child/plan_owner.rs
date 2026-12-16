//! Private launch and retirement for the installed, headless Plan process.
//! The host retains this handle until inference drains and the child exits.

use super::{spawn_with_inherited_fds, verify_plan_child, EventSender};
use freely_mac_host::local::{plan_owner_lock_path, try_lock_file, ProcessExit};
use freely_mac_host::plan_owner::{BindingFailure, Command, Receipt, Scope, INHERITED_FDS};
use freely_mac_host::protocol::{read_message, write_message};
use std::io::{self, BufReader};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::{net::UnixStream, process::ExitStatusExt};
use std::path::Path;
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Headless,
    BindingFailed(BindingFailure),
    Prepared,
    Beginning,
    Running,
    Drained,
    AuthSettled,
}

impl Phase {
    fn accept(self, scope: &Scope, receipt: Receipt) -> io::Result<Self> {
        let next = match (self, receipt) {
            (Self::Starting, Receipt::HeadlessReady { lease }) if lease == scope.lease => {
                Self::Headless
            }
            (Self::Headless, Receipt::Prepared { lease, revision })
                if lease == scope.lease && revision == scope.revision =>
            {
                Self::Prepared
            }
            (
                Self::Headless,
                Receipt::BindingFailed {
                    lease,
                    revision,
                    reason,
                },
            ) if lease == scope.lease && revision == scope.revision => Self::BindingFailed(reason),
            (Self::Beginning, Receipt::Begun { lease, revision })
                if lease == scope.lease && revision == scope.revision =>
            {
                Self::Running
            }
            (Self::Drained, Receipt::AuthSettled { lease }) if lease == scope.lease => {
                Self::AuthSettled
            }
            (phase, Receipt::InferenceDrained { lease })
                if !matches!(phase, Self::Drained | Self::AuthSettled) && lease == scope.lease =>
            {
                Self::Drained
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Unexpected Plan owner receipt",
                ))
            }
        };
        Ok(next)
    }
}

pub(in crate::host) struct PlanOwnerProcess {
    scope: Scope,
    phase: Phase,
    binding_failure: Option<BindingFailure>,
    initialization_started: bool,
    control: UnixStream,
    end: Option<UnixStream>,
    data: Option<UnixStream>,
    replies: Receiver<io::Result<Receipt>>,
    exit: Receiver<io::Result<ProcessExit>>,
    control_drained: bool,
    receipt_failed: bool,
    headless_verified: bool,
    finished: bool,
}

impl PlanOwnerProcess {
    pub(in crate::host) fn spawn(
        helper: &Path,
        runtime: &Path,
        scope: Scope,
        main: &EventSender,
    ) -> io::Result<Self> {
        if scope.lease == [0; 16] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Missing Plan owner lease",
            ));
        }
        let lock = try_lock_file(&plan_owner_lock_path(runtime))?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "The previous Plan owner is still finishing",
            )
        })?;
        let (control, child_control) = UnixStream::pair()?;
        let mut input = BufReader::new(control.try_clone()?);
        control.set_write_timeout(Some(CONTROL_WRITE_TIMEOUT))?;
        let (data, child_data) = UnixStream::pair()?;
        let (end, child_end) = UnixStream::pair()?;
        end.shutdown(Shutdown::Read)?;
        child_end.shutdown(Shutdown::Write)?;
        let fds = [
            lock.as_raw_fd(),
            child_data.as_raw_fd(),
            child_end.as_raw_fd(),
            child_control.as_raw_fd(),
        ];
        let [lock_fd, data_fd, end_fd, control_fd] = fds;
        let mut command = ProcessCommand::new(helper);
        command
            .env(
                INHERITED_FDS,
                format!("{lock_fd},{data_fd},{end_fd},{control_fd}"),
            )
            .env_remove(freely_mac_host::plan_owner::SESSION_FD)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        let mut child = spawn_with_inherited_fds(
            command,
            [
                lock.into(),
                child_data.into(),
                child_end.into(),
                child_control.into(),
            ],
        )?;
        verify_plan_child(&mut child)?;
        let pid = child.id();
        let (report, replies) = mpsc::sync_channel(5);
        let (reaped, exit) = mpsc::sync_channel(1);
        let wake = main.wake.clone();
        let read_wake = wake.clone();
        std::thread::spawn(move || {
            let result = child.wait().map(|status| ProcessExit {
                pid,
                code: status.code(),
                signal: status.signal(),
            });
            let _ = reaped.send(result);
            drop(reaped);
            wake.signal();
        });
        std::thread::spawn(move || {
            loop {
                match read_message(&mut input) {
                    Ok(Some(receipt)) => {
                        if report.send(Ok(receipt)).is_err() {
                            break;
                        }
                        read_wake.signal();
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let _ = report.send(Err(error));
                        break;
                    }
                }
            }
            drop(report);
            read_wake.signal();
        });
        Ok(Self {
            scope,
            phase: Phase::Starting,
            binding_failure: None,
            initialization_started: false,
            control,
            end: Some(end),
            data: Some(data),
            replies,
            exit,
            control_drained: false,
            receipt_failed: false,
            headless_verified: false,
            finished: false,
        })
    }

    pub(in crate::host) fn initialize(&mut self) -> io::Result<()> {
        if self.initialization_started || self.end.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid Plan owner initialization",
            ));
        }
        // Once writing starts, retirement still requires the owner's receipt.
        self.initialization_started = true;
        let initialize = Command::Initialize {
            scope: self.scope.clone(),
        };
        write_message(&mut self.control, &initialize)
    }

    /// Drain the receipt reader before accepting the exact child's exit.
    pub(in crate::host) fn poll(&mut self) -> io::Result<Option<ProcessExit>> {
        loop {
            match self.replies.try_recv() {
                Ok(receipt) => {
                    match receipt.and_then(|frame| self.phase.accept(&self.scope, frame)) {
                        Ok(phase) => {
                            self.phase = phase;
                            self.headless_verified |= phase == Phase::Headless;
                            if let Phase::BindingFailed(reason) = phase {
                                self.binding_failure = Some(reason);
                            }
                        }
                        Err(error) => {
                            self.receipt_failed = true;
                            self.end();
                            return Err(error);
                        }
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.control_drained = true;
                    self.end();
                    break;
                }
            }
        }
        if !self.control_drained {
            return Ok(None);
        }
        match self.exit.try_recv() {
            Ok(result) => {
                self.finished = true;
                result.and_then(|exit| {
                    // Without Init the exact process exit is sufficient. It
                    // may have seen the End socket close before the handshake.
                    let cancelled = !self.initialization_started && self.phase == Phase::Starting;
                    let settled = self.phase == Phase::AuthSettled && exit.code == Some(0);
                    if !self.receipt_failed && (cancelled || settled) {
                        Ok(Some(exit))
                    } else {
                        Err(io::Error::other(
                            "The Plan owner exited without successful retirement",
                        ))
                    }
                })
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                Err(io::Error::other("The Plan owner exit was not available"))
            }
        }
    }

    pub(in crate::host) fn permits_hidden_ui(&self) -> bool {
        self.headless_verified && !self.receipt_failed
    }

    pub(in crate::host) fn is_live(&self) -> bool {
        self.end.is_some() && self.binding_failure.is_none() && !self.inference_drained()
    }

    pub(in crate::host) fn binding_failure(&self, pending: &Scope) -> Option<BindingFailure> {
        self.binding_failure
            .filter(|_| !self.receipt_failed && &self.scope == pending)
    }

    pub(in crate::host) fn begun(&self) -> bool {
        self.is_live() && self.phase == Phase::Running
    }

    pub(in crate::host) fn finished(&self) -> bool {
        self.finished
    }

    /// Only called after the meeting process has inherited the data endpoint
    /// and its installed code has been attested. No inference is admitted
    /// during that launch.
    pub(in crate::host) fn begin(&mut self) -> io::Result<()> {
        if self.end.is_none() || self.phase != Phase::Prepared || self.data.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The Plan owner is not prepared",
            ));
        }
        let begin = Command::Begin {
            lease: self.scope.lease,
            revision: self.scope.revision,
        };
        if let Err(error) = write_message(&mut self.control, &begin) {
            self.end();
            return Err(error);
        }
        self.phase = Phase::Beginning;
        Ok(())
    }

    pub(in crate::host) fn take_prepared_relay(&mut self) -> Option<UnixStream> {
        if !self.is_live() || self.phase != Phase::Prepared {
            return None;
        }
        self.data.take()
    }

    /// This one-way endpoint is independent of the command queue and data
    /// relay. Closure does not kill an already admitted rotation.
    pub(in crate::host) fn end(&mut self) {
        self.end.take();
        self.data.take();
        if !self.initialization_started {
            // Cancel an uninitialized launch without sending a settings scope.
            let _ = self.control.shutdown(Shutdown::Write);
        }
    }

    pub(in crate::host) fn inference_drained(&self) -> bool {
        !self.receipt_failed && matches!(self.phase, Phase::Drained | Phase::AuthSettled)
    }
}

impl Drop for PlanOwnerProcess {
    fn drop(&mut self) {
        self.end();
        // Unblock the receipt reader if it is waiting after host retirement.
        let _ = self.control.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::ChatGptPlanAnswerSettings;

    fn scope() -> Scope {
        Scope {
            lease: [1; 16],
            revision: [2; 32],
            selected: ChatGptPlanAnswerSettings {
                account_id: "b4b3a6c7-56e9-4183-aa31-89986826c2d2".parse().unwrap(),
                model_slug: "fixture-model".into(),
            },
        }
    }

    #[test]
    fn ready_and_begun_are_exact_ordered_receipts() {
        let scope = scope();
        let headless = Receipt::HeadlessReady { lease: scope.lease };
        let prepared = || Receipt::Prepared {
            lease: scope.lease,
            revision: scope.revision,
        };
        assert!(Phase::Starting.accept(&scope, prepared()).is_err());
        assert_eq!(
            Phase::Starting.accept(&scope, headless).unwrap(),
            Phase::Headless
        );
        assert_eq!(
            Phase::Headless.accept(&scope, prepared()).unwrap(),
            Phase::Prepared
        );
        assert!(Phase::Beginning
            .accept(
                &scope,
                Receipt::Begun {
                    lease: scope.lease,
                    revision: [3; 32]
                }
            )
            .is_err());
        assert_eq!(
            Phase::Beginning
                .accept(
                    &scope,
                    Receipt::Begun {
                        lease: scope.lease,
                        revision: scope.revision
                    }
                )
                .unwrap(),
            Phase::Running
        );
    }

    #[test]
    fn binding_failure_requires_matching_scope_and_never_admits_a_meeting() {
        let scope = scope();
        let rejection = |revision| Receipt::BindingFailed {
            lease: scope.lease,
            revision,
            reason: BindingFailure::Reconnect,
        };
        assert!(Phase::Starting
            .accept(&scope, rejection(scope.revision))
            .is_err());
        assert!(Phase::Headless.accept(&scope, rejection([9; 32])).is_err());
        let rejected = Phase::Headless
            .accept(&scope, rejection(scope.revision))
            .unwrap();
        assert!(rejected
            .accept(
                &scope,
                Receipt::Prepared {
                    lease: scope.lease,
                    revision: scope.revision,
                }
            )
            .is_err());
        assert_eq!(
            rejected
                .accept(&scope, Receipt::InferenceDrained { lease: scope.lease })
                .unwrap(),
            Phase::Drained
        );
    }

    #[test]
    fn cancelling_before_init_closes_control_but_still_waits_for_the_child() {
        use std::io::Read;

        let (control, mut helper) = UnixStream::pair().unwrap();
        helper
            .set_read_timeout(Some(CONTROL_WRITE_TIMEOUT))
            .unwrap();
        let (report, replies) = mpsc::sync_channel(1);
        let (reaped, exit) = mpsc::sync_channel(1);
        let (end, _end_peer) = UnixStream::pair().unwrap();
        let mut owner = PlanOwnerProcess {
            scope: scope(),
            phase: Phase::Starting,
            binding_failure: None,
            initialization_started: false,
            control,
            end: Some(end),
            data: None,
            replies,
            exit,
            control_drained: false,
            receipt_failed: false,
            headless_verified: false,
            finished: false,
        };
        owner.end();
        assert_eq!(helper.read(&mut [0; 1]).unwrap(), 0);
        assert!(owner.initialize().is_err());
        drop(report);
        assert!(owner.poll().unwrap().is_none());
        assert!(!owner.finished());
        reaped
            .send(Ok(ProcessExit {
                pid: 123,
                code: Some(1),
                signal: None,
            }))
            .unwrap();
        assert_eq!(owner.poll().unwrap().unwrap().pid, 123);
        assert!(owner.finished());
    }

    #[test]
    fn durable_completion_cannot_overtake_inference_drain() {
        let scope = scope();
        let settled = || Receipt::AuthSettled { lease: scope.lease };
        assert!(Phase::Running.accept(&scope, settled()).is_err());
        let drained = Phase::Running
            .accept(&scope, Receipt::InferenceDrained { lease: scope.lease })
            .unwrap();
        assert_eq!(
            drained.accept(&scope, settled()).unwrap(),
            Phase::AuthSettled
        );
    }
}
