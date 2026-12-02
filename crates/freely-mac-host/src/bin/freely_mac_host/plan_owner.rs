//! Private launch and retirement for the installed, headless Plan process.
//! The host's scoped meeting transaction will retain this handle.

use super::{spawn_with_inherited_fds, verify_plan_child, EventSender};
use freely_mac_host::local::{plan_owner_lock_path, try_lock_file, ProcessExit};
use freely_mac_host::plan_owner::{Command, Receipt, Scope, INHERITED_FDS};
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
                    if !self.receipt_failed
                        && exit.code == Some(0)
                        && self.phase == Phase::AuthSettled
                    {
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
        self.end.is_some() && !self.inference_drained()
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
