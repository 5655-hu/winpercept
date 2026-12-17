//! Binary integration tests verifying real `winpercept.exe --worker-mode`
//! `JobObject` isolation, crash/kill recovery, and transparent daemon respawn.

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
use wp_core::protocol::{
    DaemonRequest, DaemonResponse, SessionAction, WorkerFrame, WorkerReplyFrame, WorkerRequest,
    WorkerResponse,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildKillGuard(Option<Child>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(ref mut c) = self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn send_pipe_req(pipe_name: &str, req: &DaemonRequest) -> Result<DaemonResponse, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_name)
        .map_err(|e| format!("open pipe {pipe_name}: {e}"))?;
    let mut payload = serde_json::to_string(req).map_err(|e| e.to_string())?;
    payload.push('\n');
    file.write_all(payload.as_bytes())
        .map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())?;

    let mut reader = BufReader::new(file);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    serde_json::from_str::<DaemonResponse>(&line)
        .map_err(|e| format!("parse DaemonResponse '{line}': {e}"))
}

fn kill_pid(pid: u32) {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
        }
    }
}

#[test]
fn real_worker_mode_job_object_kill_and_respawn() {
    let bin = env!("CARGO_BIN_EXE_winpercept");

    let mut child1 = Command::new(bin)
        .arg("--worker-mode")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .expect("spawn --worker-mode child1");

    let pid1 = child1.id();
    let job = unsafe {
        let h = CreateJobObjectW(None, None).expect("CreateJobObjectW");
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .expect("SetInformationJobObject");
        h
    };
    let assigned = unsafe { AssignProcessToJobObject(job, HANDLE(child1.as_raw_handle())).is_ok() };

    {
        let mut stdin1 = BufWriter::new(child1.stdin.take().unwrap());
        let mut stdout1 = BufReader::new(child1.stdout.take().unwrap());
        let frame = serde_json::to_string(&WorkerFrame::Request {
            id: 1,
            req: WorkerRequest::Ping,
        })
        .unwrap();
        writeln!(stdin1, "{frame}").unwrap();
        stdin1.flush().unwrap();

        let mut line = String::new();
        stdout1.read_line(&mut line).unwrap();
        let reply: WorkerReplyFrame = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(reply.id, 1);
        assert!(matches!(reply.resp, WorkerResponse::Pong { pid } if pid == pid1));
    }

    if assigned {
        unsafe {
            TerminateJobObject(job, 1).expect("TerminateJobObject");
        }
    } else {
        let _ = child1.kill();
    }
    let status1 = child1.wait().expect("wait child1");
    assert!(!status1.success());
    unsafe {
        let _ = CloseHandle(job);
    }

    // Respawn fresh --worker-mode child and verify Ping + ListWindows succeed with new PID.
    let mut child2 = Command::new(bin)
        .arg("--worker-mode")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .expect("spawn --worker-mode child2");
    let pid2 = child2.id();
    assert_ne!(pid1, pid2);

    {
        let mut stdin2 = BufWriter::new(child2.stdin.take().unwrap());
        let mut stdout2 = BufReader::new(child2.stdout.take().unwrap());

        for (id, req) in [(2, WorkerRequest::Ping), (3, WorkerRequest::ListWindows)] {
            let f = serde_json::to_string(&WorkerFrame::Request { id, req }).unwrap();
            writeln!(stdin2, "{f}").unwrap();
        }
        stdin2.flush().unwrap();

        let mut l1 = String::new();
        stdout2.read_line(&mut l1).unwrap();
        let r1: WorkerReplyFrame = serde_json::from_str(l1.trim()).unwrap();
        assert_eq!(r1.id, 2);
        assert!(matches!(r1.resp, WorkerResponse::Pong { pid } if pid == pid2));

        let mut l2 = String::new();
        stdout2.read_line(&mut l2).unwrap();
        let r2: WorkerReplyFrame = serde_json::from_str(l2.trim()).unwrap();
        assert_eq!(r2.id, 3);
        assert!(matches!(r2.resp, WorkerResponse::Windows { .. }));

        let shut = serde_json::to_string(&WorkerFrame::Shutdown).unwrap();
        writeln!(stdin2, "{shut}").unwrap();
        stdin2.flush().unwrap();
    }

    let status2 = child2.wait().expect("wait child2");
    assert!(status2.success());
}

#[test]
fn real_daemon_recovers_killed_worker_mode_child_and_serves_desktop_list() {
    let bin = env!("CARGO_BIN_EXE_winpercept");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let pipe_name = format!(r"\\.\pipe\winpercept-test-rec-{}-{}", std::process::id(), nonce);
    let temp_dir = std::env::temp_dir().join(format!("wp_rec_test_{nonce}"));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let _dir_guard = TempDirGuard(temp_dir.clone());
    let journal_path = temp_dir.join("journal.db");

    let daemon = Command::new(bin)
        .args([
            "daemon",
            "--pipe",
            &pipe_name,
            "--journal",
            &journal_path.to_string_lossy(),
            "--idle-secs",
            "30",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .expect("spawn real winpercept daemon");
    let mut daemon_guard = ChildKillGuard(Some(daemon));

    let deadline = Instant::now() + Duration::from_secs(5);
    let status1 = loop {
        match send_pipe_req(
            &pipe_name,
            &DaemonRequest::SessionControl {
                action: SessionAction::Status,
            },
        ) {
            Ok(DaemonResponse::SessionStatus(st)) => break st,
            _ if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => panic!("daemon pipe failed to become ready: {e}"),
            Ok(other) => panic!("unexpected status reply: {other:?}"),
        }
    };

    let pid1 = status1.worker_pid.expect("daemon must report worker_pid");
    assert_eq!(status1.worker_restarts, 0);

    // Kill the --worker-mode child externally and verify daemon recovers on DesktopList.
    kill_pid(pid1);
    std::thread::sleep(Duration::from_millis(120));

    let dl = send_pipe_req(&pipe_name, &DaemonRequest::DesktopList)
        .expect("DesktopList after worker kill");
    assert!(
        matches!(dl, DaemonResponse::DesktopList(_)),
        "expected DesktopList recovery, got {dl:?}"
    );

    let status2 = match send_pipe_req(
        &pipe_name,
        &DaemonRequest::SessionControl {
            action: SessionAction::Status,
        },
    )
    .expect("SessionStatus after recovery")
    {
        DaemonResponse::SessionStatus(st) => st,
        other => panic!("unexpected SessionStatus: {other:?}"),
    };

    let pid2 = status2.worker_pid.expect("recovered worker_pid");
    assert!(status2.worker_restarts >= 1, "expected worker_restarts >= 1");
    assert_ne!(pid1, pid2, "expected new worker_pid after recovery");

    let _ = send_pipe_req(
        &pipe_name,
        &DaemonRequest::SessionControl {
            action: SessionAction::Shutdown,
        },
    );
    if let Some(mut c) = daemon_guard.0.take() {
        let _ = c.wait();
    }
}
