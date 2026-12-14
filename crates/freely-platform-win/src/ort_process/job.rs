use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{WaitForSingleObject, CREATE_NO_WINDOW};

const TERMINATION_WAIT_MS: u32 = 1000;

pub(super) struct JobChild {
    pub child: Child,
    job: Option<OwnedHandle>,
}

impl JobChild {
    pub fn spawn(
        executable: &Path,
        model_root: &Path,
        flag: &str,
        arguments: &[&str],
    ) -> io::Result<Self> {
        let executable = executable.canonicalize()?;
        if executable != std::env::current_exe()?.canonicalize()? || !model_root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "speech worker requires Freely's current executable and an absolute model directory",
            ));
        }
        let directory = executable.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut command = Command::new(&executable);
        command
            .arg(flag)
            .arg(model_root)
            .args(arguments)
            .current_dir(directory)
            .env_clear()
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Windows needs this variable for activation contexts. The model location and
        // packaged runtime are resolved without inheriting credentials or DLL overrides.
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", system_root);
        }
        Self::start(command)
    }

    fn start(mut command: Command) -> io::Result<Self> {
        let job = create_job()?;
        let handle = HANDLE(job.as_raw_handle());
        let child = command.spawn()?;
        let worker = Self {
            child,
            job: Some(job),
        };
        // The child blocks at START until this call succeeds. If assignment fails,
        // the guard terminates the child without authorizing native inference.
        unsafe {
            AssignProcessToJobObject(handle, HANDLE(worker.child.as_raw_handle()))
                .map_err(win32_error)?;
        }
        Ok(worker)
    }

    pub fn stop(&mut self) -> bool {
        drop(self.job.take());
        let _ = self.child.kill();
        let handle = HANDLE(self.child.as_raw_handle());
        // This is a process handle owned by Child and still valid for the wait.
        let result = unsafe { WaitForSingleObject(handle, TERMINATION_WAIT_MS) };
        if result == WAIT_OBJECT_0 {
            let _ = self.child.try_wait();
            return true;
        }
        tracing::warn!("speech worker did not acknowledge process termination");
        false
    }
}

impl Drop for JobChild {
    fn drop(&mut self) {
        if self.job.is_some() {
            self.stop();
        }
    }
}

fn create_job() -> io::Result<OwnedHandle> {
    // The null security attributes create a handle that the child cannot inherit.
    let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()).map_err(win32_error)? };
    let job = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .map_err(win32_error)?;
    }
    Ok(job)
}

fn win32_error(error: windows::core::Error) -> io::Error {
    io::Error::other(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn last_job_handle_terminates_the_worker() {
        const CHILD: &str = "FREELY_TEST_ORT_JOB_CHILD";
        const READY: &str = "freely-ort-job-ready";
        if std::env::var_os(CHILD).is_some() {
            // The parent-owned job should terminate this process regardless of its work.
            // The test harness can write a test name without a trailing newline.
            writeln!(io::stdout().lock(), "\n{READY}").unwrap();
            thread::sleep(Duration::from_secs(15));
            return;
        }

        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "ort_process::job::tests::last_job_handle_terminates_the_worker",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut worker = JobChild::start(command).unwrap();
        let pipe = worker.child.stdout.take().unwrap();
        let (signal, ready) = mpsc::channel();
        let reading = thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if line.trim() == READY {
                    let _ = signal.send(());
                    break;
                }
            }
        });
        let started = ready.recv_timeout(Duration::from_secs(5));
        if started.is_err() {
            worker.stop();
        }
        started.expect("the child did not start the fixture");
        reading.join().unwrap();
        assert!(worker.child.try_wait().unwrap().is_none());
        drop(worker.job.take());
        let result = unsafe {
            WaitForSingleObject(HANDLE(worker.child.as_raw_handle()), TERMINATION_WAIT_MS)
        };
        if result != WAIT_OBJECT_0 {
            worker.stop();
        }
        assert_eq!(
            result, WAIT_OBJECT_0,
            "worker survived closing its Job Object"
        );
    }
}
