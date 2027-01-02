//! One running LiteMark per user: launching the app again with files hands
//! them to the running window instead of opening a second window.
//!
//! Over a socket in the user's runtime directory on Unix, and over a named
//! pipe on Windows. The message is one absolute path per line. If a name has a
//! line break in it, the message starts with a zero byte and every path ends
//! with one instead, which no path can contain. Ordinary names keep the form
//! older versions understand, as one may still be running after an update.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

/// Longest message that is read, so a stray client can't grow it.
#[cfg(any(unix, windows))]
const MAX_MESSAGE_BYTES: u64 = 1024 * 1024;

pub enum Claim {
    /// Another LiteMark took the files; this process should exit.
    HandedOff,
    /// This process is the main one. Files sent by later launches arrive here.
    Primary(Option<Receiver<PathBuf>>),
}

#[cfg(unix)]
pub fn claim(files: &[PathBuf]) -> Claim {
    let Some(dir) = dirs::runtime_dir().or_else(dirs::cache_dir) else {
        return Claim::Primary(None);
    };
    // The socket lives in a directory only this user can enter, so it is never
    // reachable by others, even in the moment between `bind` and `chmod`.
    let private = dir.join("litemark");
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let made = std::fs::DirBuilder::new().mode(0o700).create(&private);
        if made.is_err() && !private.is_dir() {
            return Claim::Primary(None);
        }
        let _ = std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700));
    }
    claim_at(&private.join("litemark.sock"), files)
}

#[cfg(windows)]
pub fn claim(files: &[PathBuf]) -> Claim {
    // Pipe names are machine-wide, so keep each user's, and each sign-in
    // session's (Remote Desktop next to the local screen), apart.
    let user: String = std::env::var("USERNAME")
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    claim_at(
        &format!(r"\\.\pipe\litemark-{user}-{}", session_id()),
        files,
    )
}

#[cfg(windows)]
fn session_id() -> u32 {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    let mut session = 0;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    session
}

/// The user a process runs as, as a `TOKEN_USER` buffer (8-byte aligned).
#[cfg(windows)]
fn token_user(process: windows_sys::Win32::Foundation::HANDLE) -> Option<Vec<u64>> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::OpenProcessToken;

    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let mut len = 0;
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len) };
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
    let ok = len != 0
        && unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) }
            != 0;
    unsafe { CloseHandle(token) };
    ok.then_some(buf)
}

/// Whether the process serving this pipe runs as the same user as we do. The
/// pipe name is machine-wide, so another user could have created it first and
/// would otherwise be handed our file paths.
#[cfg(windows)]
fn served_by_us(pipe: &std::fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{EqualSid, TOKEN_USER};
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let mut pid = 0;
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle() as _, &mut pid) } == 0 {
        return false;
    }
    let server = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if server.is_null() {
        return false;
    }
    let theirs = token_user(server);
    unsafe { CloseHandle(server) };
    let ours = token_user(unsafe { GetCurrentProcess() });
    match (theirs, ours) {
        (Some(a), Some(b)) => unsafe {
            let a = (*(a.as_ptr() as *const TOKEN_USER)).User.Sid;
            let b = (*(b.as_ptr() as *const TOKEN_USER)).User.Sid;
            EqualSid(a, b) != 0
        },
        _ => false,
    }
}

#[cfg(not(any(unix, windows)))]
pub fn claim(_files: &[PathBuf]) -> Claim {
    Claim::Primary(None)
}

/// `files` as a message, in the form described at the top.
#[cfg(any(unix, windows))]
fn message(files: &[PathBuf]) -> Vec<u8> {
    let paths = || files.iter().map(|file| file.as_os_str().as_encoded_bytes());
    let mut message = Vec::new();
    let mut end = b'\n';
    if paths().any(|path| path.contains(&end)) {
        end = 0;
        message.push(end);
    }
    for path in paths() {
        message.extend_from_slice(path);
        message.push(end);
    }
    message
}

/// The paths of a message, up to where it stops or breaks off.
#[cfg(any(windows, test))]
fn read_paths(stream: impl std::io::Read) -> Vec<PathBuf> {
    use std::io::Read;

    let mut message = Vec::new();
    // An error or a timeout ends the message, and what came before it counts.
    let _ = stream.take(MAX_MESSAGE_BYTES).read_to_end(&mut message);
    parse_paths(&message)
}

#[cfg(any(unix, windows))]
fn parse_paths(message: &[u8]) -> Vec<PathBuf> {
    let (end, paths) = match message.split_first() {
        Some((0, paths)) => (0, paths),
        _ => (b'\n', message),
    };
    paths
        .split_inclusive(|byte| *byte == end)
        .filter_map(|path| path.strip_suffix(&[end]))
        .filter(|path| !path.is_empty())
        .map(|path| path_from_bytes(path.to_vec()))
        .collect()
}

/// Like `read_paths`, but stops once `limit` has passed in total rather than
/// resetting the timeout after each byte (a slow-trickling peer can't hold the
/// accept loop open for hours).
#[cfg(unix)]
fn read_paths_within(
    stream: &mut std::os::unix::net::UnixStream,
    limit: std::time::Duration,
) -> Vec<PathBuf> {
    use std::io::Read;
    use std::time::Instant;

    let deadline = Instant::now() + limit;
    let max_bytes = MAX_MESSAGE_BYTES as usize;
    let mut message = Vec::new();
    let mut chunk = [0u8; 4096];
    while message.len() < max_bytes {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        let want = (max_bytes - message.len()).min(chunk.len());
        match stream.read(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => message.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    parse_paths(&message)
}

#[cfg(unix)]
fn path_from_bytes(bytes: Vec<u8>) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(bytes).into()
}

#[cfg(windows)]
fn path_from_bytes(bytes: Vec<u8>) -> PathBuf {
    String::from_utf8_lossy(&bytes).into_owned().into()
}

#[cfg(windows)]
fn connect_pipe(pipe: &str) -> Option<std::fs::File> {
    const ERROR_PIPE_BUSY: i32 = 231;
    for _ in 0..20 {
        match std::fs::OpenOptions::new().write(true).open(pipe) {
            Ok(f) => return Some(f),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => return None,
        }
    }
    None
}

/// One server end of the pipe. The first one claims the name, so a second
/// LiteMark can't also become the main one. Returned as an integer so it can
/// move between threads.
#[cfg(windows)]
fn create_pipe_instance(pipe: &str, first: bool) -> Option<usize> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND,
    };
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    let wide: Vec<u16> = std::ffi::OsStr::new(pipe)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut open_mode = PIPE_ACCESS_INBOUND;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    // Default security: only this user (and admins) may write to the pipe.
    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            0,
            8192,
            0,
            std::ptr::null(),
        )
    };
    (handle != INVALID_HANDLE_VALUE).then_some(handle as usize)
}

#[cfg(windows)]
fn claim_at(pipe: &str, files: &[PathBuf]) -> Claim {
    use std::io::Write;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_PIPE_CONNECTED};
    use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
    use windows_sys::Win32::System::IO::CancelIoEx;

    if let Some(mut stream) = connect_pipe(pipe) {
        // Another LiteMark is already running. With no file, or when it isn't
        // this user's, open a plain window.
        if files.is_empty() || !served_by_us(&stream) {
            return Claim::Primary(None);
        }
        return if stream.write_all(&message(files)).is_ok() {
            Claim::HandedOff
        } else {
            // It answered but took nothing.
            Claim::Primary(None)
        };
    }
    let Some(first) = create_pipe_instance(pipe, true) else {
        return Claim::Primary(None);
    };
    let pipe = pipe.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut current = first;
        loop {
            let connected = unsafe { ConnectNamedPipe(current as _, std::ptr::null_mut()) };
            if connected == 0 && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
                unsafe { CloseHandle(current as _) };
                match create_pipe_instance(&pipe, false) {
                    Some(next) => current = next,
                    None => return,
                }
                continue;
            }
            // Open the next end before serving this one, so the name is never
            // free for another process to claim.
            let next = create_pipe_instance(&pipe, false);
            let stream = std::sync::Arc::new(unsafe {
                std::fs::File::from_raw_handle(current as RawHandle)
            });
            let tx = tx.clone();
            // Its own thread: a client that connects and says nothing must
            // not block the rest.
            std::thread::spawn(move || {
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                let reader = stream.clone();
                std::thread::spawn(move || {
                    let _ = done_tx.send(read_paths(&*reader));
                });
                let Ok(paths) = done_rx.recv_timeout(std::time::Duration::from_secs(2)) else {
                    // Silent client: abort the blocked read so its thread
                    // ends and the pipe closes. `stream` is still held
                    // here, so the handle is valid.
                    unsafe { CancelIoEx(stream.as_raw_handle() as _, std::ptr::null()) };
                    return;
                };
                for path in paths {
                    let _ = tx.send(path);
                }
            });
            match next {
                Some(next) => current = next,
                None => return,
            }
        }
    });
    Claim::Primary(Some(rx))
}

#[cfg(unix)]
fn claim_at(sock: &std::path::Path, files: &[PathBuf]) -> Claim {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    if let Ok(mut stream) = UnixStream::connect(sock) {
        // Another LiteMark is already running. With no file, or when it
        // answered but took nothing, open a plain window and leave its socket
        // alone so it stays reachable.
        return if !files.is_empty() && stream.write_all(&message(files)).is_ok() {
            Claim::HandedOff
        } else {
            Claim::Primary(None)
        };
    }
    // Nobody is listening (or the socket is left over from a crash).
    let _ = std::fs::remove_file(sock);
    if let Some(parent) = sock.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(listener) = UnixListener::bind(sock) else {
        return Claim::Primary(None);
    };
    let _ = std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o600));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            // A client that connects and trickles or says nothing must not
            // hold the accept loop past two seconds in total.
            for path in read_paths_within(&mut stream, std::time::Duration::from_secs(2)) {
                if tx.send(path).is_err() {
                    return;
                }
            }
        }
    });
    Claim::Primary(Some(rx))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_second_launch_hands_its_files_to_the_first() {
        let dir = std::env::temp_dir().join(format!("litemark-si-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("litemark.sock");
        // The second name isn't text, and the list is longer than one read.
        let mut files = vec![dir.join("a.md"), path_from_bytes(b"/n/caf\xe9.md".to_vec())];
        files.extend((0..500).map(|i| dir.join(format!("a longer note name {i}.md"))));

        let Claim::Primary(Some(rx)) = claim_at(&sock, &[]) else {
            panic!("first launch should be the main one");
        };
        // A launch with no file leaves the socket alone.
        assert!(matches!(claim_at(&sock, &[]), Claim::Primary(None)));
        assert!(matches!(claim_at(&sock, &files), Claim::HandedOff));
        for file in &files {
            let got = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
            assert_eq!(got, *file);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_message_that_breaks_off_gives_only_whole_paths() {
        let paths = |message: &[u8]| read_paths(message);
        assert_eq!(
            paths(b"/a.md\n\n/b.md\n/half"),
            [PathBuf::from("/a.md"), PathBuf::from("/b.md")]
        );
        assert_eq!(paths(b"\0/a.md\0/half"), [PathBuf::from("/a.md")]);
        assert!(paths(b"").is_empty());

        // Never read on after an error: a silent client would block for good.
        struct Silent(u32);
        impl std::io::Read for Silent {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                self.0 += 1;
                assert_eq!(self.0, 1);
                Err(std::io::ErrorKind::TimedOut.into())
            }
        }
        assert!(read_paths(Silent(0)).is_empty());
    }

    #[test]
    fn a_line_break_in_a_name_does_not_split_it() {
        let plain = PathBuf::from("/n/a.md");
        let broken = PathBuf::from("/n/two\nlines.md");
        let files = [plain.clone(), broken];
        assert_eq!(read_paths(&message(&files)[..]), files);
        // Versions before this form read one path per line.
        assert_eq!(message(&[plain]), b"/n/a.md\n");
    }

    #[test]
    fn claim_at_creates_missing_parent_directory() {
        let base = std::env::temp_dir().join(format!("litemark-ipc-mkdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sock = base.join("nested").join("dir").join("sock");
        let Claim::Primary(Some(rx)) = claim_at(&sock, &[]) else {
            panic!("claim_at should create the missing parent directory and bind");
        };
        let target = PathBuf::from("/notes/hello.md");
        assert!(matches!(
            claim_at(&sock, std::slice::from_ref(&target)),
            Claim::HandedOff
        ));
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
            target
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn slow_trickle_client_is_cut_off_at_total_deadline() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        let trickle = std::thread::spawn(move || {
            for b in b"/a/b/c/d/e/f/g/h\n" {
                std::thread::sleep(Duration::from_millis(80));
                if writer.write_all(&[*b]).is_err() {
                    break;
                }
            }
        });
        let started = Instant::now();
        let paths = read_paths_within(&mut reader, Duration::from_millis(250));
        let took = started.elapsed();
        drop(reader);
        trickle.join().unwrap();
        assert!(paths.is_empty(), "incomplete path should not be emitted");
        assert!(
            took < Duration::from_millis(700),
            "slow trickle held reader open past total deadline: {took:?}"
        );
    }

    #[test]
    #[ignore = "timing"]
    fn plan_fix_bench_ipc_slow_loris() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let base = std::env::temp_dir().join(format!("litemark-bench-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let missing_sock = base.join("no-such-dir").join("sock");
        let missing_ok = matches!(claim_at(&missing_sock, &[]), Claim::Primary(Some(_)));

        let sock = base.join("sock");
        let Claim::Primary(Some(rx)) = claim_at(&sock, &[]) else {
            panic!("primary failed");
        };
        let sock_slow = sock.clone();
        let slow = std::thread::spawn(move || {
            let mut s = UnixStream::connect(&sock_slow).unwrap();
            for b in *b"/ab\n" {
                std::thread::sleep(Duration::from_millis(1200));
                if s.write_all(&[b]).is_err() {
                    break;
                }
            }
        });
        std::thread::sleep(Duration::from_millis(100));
        let sent_at = Instant::now();
        let sock_fast = sock.clone();
        let fast = std::thread::spawn(move || {
            let mut s = UnixStream::connect(&sock_fast).unwrap();
            s.write_all(b"/legit.md\n").unwrap();
        });
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let legit_latency = sent_at.elapsed();
        drop(rx);
        slow.join().unwrap();
        fast.join().unwrap();
        let _ = std::fs::remove_dir_all(&base);
        println!(
            "[A4-ipc] missing_parent_ok={missing_ok}, slow-loris (4x1.2s): first_received={got:?} in {legit_latency:?}"
        );
        assert!(missing_ok);
        assert_eq!(got, PathBuf::from("/legit.md"));
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn a_second_launch_hands_its_files_to_the_first() {
        let pipe = format!(r"\\.\pipe\litemark-test-{}", std::process::id());
        let files: Vec<PathBuf> = (0..500)
            .map(|i| PathBuf::from(format!(r"C:\notes\a longer note name {i}.md")))
            .collect();

        let Claim::Primary(Some(rx)) = claim_at(&pipe, &[]) else {
            panic!("first launch should be the main one");
        };
        // A launch with no file leaves the pipe alone.
        assert!(matches!(claim_at(&pipe, &[]), Claim::Primary(None)));
        // A pipe this process created passes the owner check.
        let client = connect_pipe(&pipe).unwrap();
        assert!(served_by_us(&client));
        drop(client);
        // The name is taken: nobody else can claim it as the first instance.
        assert!(create_pipe_instance(&pipe, true).is_none());
        for _ in 0..2 {
            assert!(matches!(claim_at(&pipe, &files), Claim::HandedOff));
            for file in &files {
                let got = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
                assert_eq!(got, *file);
            }
        }
    }
}

#[cfg(all(test, windows))]
mod windows_silent_client_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_silent_client_is_dropped_and_does_not_block_others() {
        let pipe = format!(r"\\.\pipe\litemark-test-silent-{}", std::process::id());
        let Claim::Primary(Some(rx)) = claim_at(&pipe, &[]) else {
            panic!("first launch should be the main one");
        };
        let mut silent = connect_pipe(&pipe).unwrap();
        // Another launch still gets through while the silent one is connected.
        let files = [std::env::temp_dir()];
        assert!(matches!(claim_at(&pipe, &files), Claim::HandedOff));
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        // After the timeout the server closes its end, so writing fails.
        std::thread::sleep(std::time::Duration::from_millis(3000));
        assert!(silent.write_all(b"late\n").is_err());
    }
}
