use crate::contract::*;
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    marker::PhantomData,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};
thread_local! { static LEVELS: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) }; }
thread_local! { static ROOT: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) }; }
pub struct Guard {
    file: Option<File>,
    level: u8,
    _thread: PhantomData<Rc<()>>,
}
impl Guard {
    pub fn transaction() -> Result<Self> {
        Self::enter(3, None)
    }
    fn enter(level: u8, file: Option<File>) -> Result<Self> {
        LEVELS.with(|s| {
            if s.borrow().last().is_some_and(|v| *v >= level) {
                Err(Error::InvariantViolation("lock order".into()))
            } else {
                s.borrow_mut().push(level);
                Ok(Self {
                    file,
                    level,
                    _thread: PhantomData,
                })
            }
        })
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(f) = &self.file {
            use std::os::windows::io::AsRawHandle;
            let mut ov = unsafe { std::mem::zeroed() };
            unsafe {
                windows_sys::Win32::Storage::FileSystem::UnlockFileEx(
                    f.as_raw_handle(),
                    0,
                    1,
                    0,
                    &mut ov,
                );
            }
        }
        if self.level == 1 {
            ROOT.with(|r| *r.borrow_mut() = None);
        }
        LEVELS.with(|s| {
            let popped = s.borrow_mut().pop();
            debug_assert_eq!(popped, Some(self.level));
        });
    }
}
pub fn lock(root: &Path, role: &str, exclusive: bool, timeout: Duration) -> Result<Guard> {
    crate::db::local_path(root)?;
    let level = if role == "lifecycle" { 1 } else { 2 };
    LEVELS.with(|s| {
        if s.borrow().last().is_some_and(|v| *v >= level) {
            Err(Error::InvariantViolation("lock order".into()))
        } else if level == 2 && !s.borrow().contains(&1) {
            Err(Error::InvariantViolation("lifecycle required".into()))
        } else {
            Ok(())
        }
    })?;
    if ![
        "lifecycle",
        "archive",
        "views",
        "model",
        "model-launch",
        "refresh",
    ]
    .contains(&role)
        && !(role.starts_with("note-")
            && role.len() == 21
            && role[5..].bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(Error::InvalidInput("lock role".into()));
    }
    std::fs::create_dir_all(root.join("locks"))?;
    crate::db::reject_reparse(&root.join("locks").join(format!("{role}.lock")))?;
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("locks").join(format!("{role}.lock")))?;
    let start = Instant::now();
    loop {
        #[cfg(windows)]
        let result = {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::*;
            let mut ov = unsafe { std::mem::zeroed() };
            if unsafe {
                LockFileEx(
                    f.as_raw_handle(),
                    LOCKFILE_FAIL_IMMEDIATELY
                        | if exclusive {
                            LOCKFILE_EXCLUSIVE_LOCK
                        } else {
                            0
                        },
                    0,
                    1,
                    0,
                    &mut ov,
                )
            } != 0
            {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        };
        #[cfg(not(windows))]
        let result: std::io::Result<()> = {
            let _ = exclusive;
            Ok(())
        };
        match result {
            Ok(()) => {
                let g = Guard::enter(level, Some(f))?;
                if level == 1 {
                    ROOT.with(|r| {
                        *r.borrow_mut() =
                            Some(std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf()))
                    });
                }
                return Ok(g);
            }
            Err(e) => {
                if start.elapsed() >= timeout || e.raw_os_error() != Some(33) {
                    return Err(e.into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
pub fn shared(root: &Path) -> Result<Option<Guard>> {
    if LEVELS.with(|s| s.borrow().contains(&1)) {
        if !ROOT.with(|r| {
            r.borrow().as_ref()
                == Some(&std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf()))
        }) {
            return Err(Error::InvariantViolation(
                "nested different instance lifecycle".into(),
            ));
        }
        return Ok(None);
    }
    Ok(Some(lock(
        root,
        "lifecycle",
        false,
        Duration::from_millis(1500),
    )?))
}
pub fn for_connection(c: &rusqlite::Connection) -> Result<Option<Guard>> {
    let p = c
        .path()
        .ok_or_else(|| Error::InvalidInput("connection path".into()))?;
    let root = Path::new(p)
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| Error::InvalidInput("instance path".into()))?;
    shared(root)
}

/// 单笔记锁键只包含稳定路径哈希，不把用户路径拼入锁文件名。
pub fn note_role(path: &str) -> String {
    format!("note-{}", &crate::objects::sha(path.as_bytes())[..16])
}
/// 挂起创建后先加入 JobObject，再恢复主线程，消除子进程逃逸窗口。
#[cfg(windows)]
pub struct JobProcess {
    job: windows_sys::Win32::Foundation::HANDLE,
    process: windows_sys::Win32::Foundation::HANDLE,
}
#[cfg(windows)]
impl JobProcess {
    pub fn spawn(bin: &Path, args: &[String]) -> Result<Self> {
        Self::spawn_with_env(bin, args, &[], &[], None)
    }
    pub(crate) fn spawn_with_key(bin: &Path, args: &[String], key: Option<&str>) -> Result<Self> {
        match key {
            Some(secret) => Self::spawn_with_env(
                bin,
                args,
                &["LLAMA_API_KEY"],
                &[("LLAMA_API_KEY", secret)],
                None,
            ),
            None => Self::spawn_with_env(bin, args, &[], &[], None),
        }
    }
    pub(crate) fn spawn_without_proxy(
        bin: &Path,
        args: &[String],
        stdout: Option<File>,
        stderr: File,
    ) -> Result<Self> {
        Self::spawn_with_env(
            bin,
            args,
            &["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"],
            &[],
            Some((stdout, stderr)),
        )
    }
    fn spawn_with_env(
        bin: &Path,
        args: &[String],
        remove_env: &[&str],
        set_env: &[(&str, &str)],
        capture: Option<(Option<File>, File)>,
    ) -> Result<Self> {
        use std::os::windows::ffi::OsStrExt;
        let environment = (!remove_env.is_empty() || !set_env.is_empty()).then(|| {
            let mut vars = std::env::vars_os()
                .filter(|(name, _)| {
                    !remove_env.iter().any(|r| name.eq_ignore_ascii_case(r))
                        && !set_env.iter().any(|(k, _)| name.eq_ignore_ascii_case(k))
                })
                .collect::<Vec<_>>();
            for (k, v) in set_env {
                vars.push(((*k).into(), (*v).into()));
            }
            vars.sort_by_cached_key(|(name, _)| name.to_string_lossy().to_uppercase());
            let mut block = Vec::new();
            for (name, value) in vars {
                block.extend(name.encode_wide());
                block.push(b'=' as u16);
                block.extend(value.encode_wide());
                block.push(0);
            }
            if block.is_empty() {
                block.push(0);
            }
            block.push(0);
            block
        });
        use windows_sys::Win32::{
            Foundation::*,
            System::{JobObjects::*, Threading::*},
        };
        fn quote(s: &str) -> String {
            let mut out = String::from("\"");
            let mut slashes = 0;
            for ch in s.chars() {
                if ch == '\\' {
                    slashes += 1;
                    continue;
                }
                if ch == '"' {
                    out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                } else {
                    out.extend(std::iter::repeat_n('\\', slashes));
                }
                slashes = 0;
                out.push(ch);
            }
            out.extend(std::iter::repeat_n('\\', slashes * 2));
            out.push('"');
            out
        }
        let resolved;
        let bin = if bin.is_absolute() {
            resolved = crate::documents::safe_readonly_external_file(bin)?;
            resolved.as_path()
        } else {
            bin
        };
        let executable = bin
            .to_str()
            .ok_or_else(|| Error::InvalidInput("invalid executable path".into()))?;
        if executable.contains(['\r', '\n', '\0']) || args.iter().any(|a| a.contains('\0')) {
            return Err(Error::InvalidInput("process argument".into()));
        }
        let command = std::iter::once(executable.to_string())
            .chain(args.iter().cloned())
            .map(|s| quote(&s))
            .collect::<Vec<_>>()
            .join(" ");
        let mut wide: Vec<u16> = std::ffi::OsStr::new(&command)
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe {
            // 只继承本次任务的三个句柄，避免并发作业泄露管道或 MCP 标准输出。
            use std::os::windows::io::AsRawHandle;
            let mut si: STARTUPINFOEXW = std::mem::zeroed();
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            let mut storage = Vec::<usize>::new();
            let mut handles = Vec::new();
            let streams;
            let mut flags = CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
            let inherit = capture.is_some();
            if let Some((out, err)) = capture {
                streams = [
                    File::open("NUL")?,
                    match out {
                        Some(f) => f,
                        None => File::create("NUL")?,
                    },
                    err,
                ];
                for f in &streams {
                    let h = f.as_raw_handle();
                    if SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0 {
                        return Err(std::io::Error::last_os_error().into());
                    }
                    handles.push(h);
                }
                si.StartupInfo.hStdInput = handles[0];
                si.StartupInfo.hStdOutput = handles[1];
                si.StartupInfo.hStdError = handles[2];
                let mut size = 0;
                InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
                storage.resize(size.div_ceil(std::mem::size_of::<usize>()), 0);
                let list = storage.as_mut_ptr().cast();
                if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                si.lpAttributeList = list;
                si.StartupInfo.cb = std::mem::size_of_val(&si) as u32;
                flags |= EXTENDED_STARTUPINFO_PRESENT;
            }
            struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
            impl Drop for Attributes {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe { DeleteProcThreadAttributeList(self.0) }
                    }
                }
            }
            let _attrs = Attributes(si.lpAttributeList);
            if inherit
                && UpdateProcThreadAttribute(
                    si.lpAttributeList,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    handles.as_ptr().cast(),
                    std::mem::size_of_val(handles.as_slice()),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                ) == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as _,
                std::mem::size_of_val(&limits) as u32,
            ) == 0
            {
                let err = std::io::Error::last_os_error();
                CloseHandle(job);
                return Err(err.into());
            }
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            if CreateProcessW(
                std::ptr::null(),
                wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                inherit.into(),
                flags,
                environment
                    .as_ref()
                    .map_or(std::ptr::null(), |v| v.as_ptr().cast()),
                std::ptr::null(),
                &si.StartupInfo,
                &mut pi,
            ) == 0
            {
                let err = std::io::Error::last_os_error();
                CloseHandle(job);
                return Err(err.into());
            }
            if AssignProcessToJobObject(job, pi.hProcess) == 0
                || ResumeThread(pi.hThread) == u32::MAX
            {
                let err = std::io::Error::last_os_error();
                TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                CloseHandle(job);
                return Err(err.into());
            }
            CloseHandle(pi.hThread);
            Ok(Self {
                job,
                process: pi.hProcess,
            })
        }
    }
    pub fn try_wait(&mut self) -> Result<Option<u32>> {
        use windows_sys::Win32::{Foundation::*, System::Threading::*};
        match unsafe { WaitForSingleObject(self.process, 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(self.process, &mut code) } == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                Ok(Some(code))
            }
            _ => Err(std::io::Error::last_os_error().into()),
        }
    }
}
#[cfg(windows)]
impl Drop for JobProcess {
    fn drop(&mut self) {
        unsafe {
            use windows_sys::Win32::{
                Foundation::CloseHandle, System::Threading::WaitForSingleObject,
            };
            CloseHandle(self.job);
            WaitForSingleObject(self.process, 5000);
            CloseHandle(self.process);
        }
    }
}
#[cfg(not(windows))]
pub struct JobProcess;
#[cfg(not(windows))]
impl JobProcess {
    pub fn spawn(_: &Path, _: &[String]) -> Result<Self> {
        Err(Error::InvalidInput("Win32 JobObject required".into()))
    }
    pub(crate) fn spawn_without_proxy(
        _: &Path,
        _: &[String],
        _: Option<File>,
        _: File,
    ) -> Result<Self> {
        Err(Error::InvalidInput("Win32 JobObject required".into()))
    }
    pub fn try_wait(&mut self) -> Result<Option<u32>> {
        Ok(None)
    }
}

#[cfg(windows)]
impl JobProcess {
    pub fn pid(&self) -> u32 {
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(self.process) }
    }
}

#[cfg(windows)]
pub fn private_pipe(
    name: &str,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use std::{io::Error, mem::size_of, ptr::null_mut};
    use windows_sys::Win32::{Foundation::*, Security::*, System::Threading::*};
    // 所有指针只在 CreateNamedPipeW 返回前使用。按实际 TokenUser 构造唯一 ACE。
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(Error::last_os_error());
        }
        let mut user = [0usize; 128];
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenUser,
            user.as_mut_ptr().cast(),
            std::mem::size_of_val(&user) as _,
            &mut len,
        );
        CloseHandle(token);
        if ok == 0 {
            return Err(Error::last_os_error());
        }
        let sid = (*(user.as_ptr().cast::<TOKEN_USER>())).User.Sid;
        let mut buf = [0u32; 128];
        let acl = buf.as_mut_ptr().cast();
        let mut sd: SECURITY_DESCRIPTOR = std::mem::zeroed();
        if InitializeAcl(acl, 512, 2) == 0
            || AddAccessAllowedAce(acl, 2, GENERIC_ALL, sid) == 0
            || InitializeSecurityDescriptor((&raw mut sd).cast(), 1) == 0
            || SetSecurityDescriptorDacl((&raw mut sd).cast(), 1, acl, 0) == 0
        {
            return Err(Error::last_os_error());
        }
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as _,
            lpSecurityDescriptor: (&raw mut sd).cast(),
            bInheritHandle: 0,
        };
        tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut sa).cast())
    }
}

#[cfg(windows)]
pub fn tcp_owner(port: u16, remote: u16, pid: u32, listener: bool) -> bool {
    use windows_sys::Win32::{NetworkManagement::IpHelper::*, Networking::WinSock::AF_INET};
    let mut size = 0;
    // MIB_TCPTABLE_OWNER_PID 为一个 DWORD 计数，后接每行 6 个 DWORD。
    unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET as _,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if size < 4 || pid == 0 {
            return false;
        }
        let mut buf = vec![0u32; (size as usize).div_ceil(4) + 1024];
        size = (buf.len() * 4) as _;
        if GetExtendedTcpTable(
            buf.as_mut_ptr().cast(),
            &mut size,
            0,
            AF_INET as _,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        ) != 0
        {
            return false;
        }
        let ip = u32::from_ne_bytes([127, 0, 0, 1]);
        let mut peers = Vec::new();
        let mut owners = Vec::new();
        for row in buf[1..].chunks_exact(6).take(buf[0] as usize) {
            if row[1] != ip || u16::from_be(row[2] as u16) != port {
                continue;
            }
            if row[0] == 2 {
                owners.push(row[5])
            }
            if row[0] == 5 && row[3] == ip && u16::from_be(row[4] as u16) == remote {
                peers.push(row[5])
            }
        }
        peers == [pid] && (!listener || owners == [pid])
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn job_process_try_wait_reports_exit_code_259() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("exit259.rs");
        let bin = dir.path().join("exit259.exe");
        std::fs::write(&src, "fn main() { std::process::exit(259); }\n")?;
        let status = std::process::Command::new("rustc")
            .arg(&src)
            .arg("-o")
            .arg(&bin)
            .status()?;
        assert!(status.success());
        let mut child = JobProcess::spawn(&bin, &[])?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let code = loop {
            if let Some(code) = child.try_wait()? {
                break code;
            }
            assert!(
                Instant::now() < deadline,
                "exit code 259 must not hang try_wait"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(code, 259);
        Ok(())
    }

    #[test]
    fn job_process_spawn_preserves_os_error() {
        let err = JobProcess::spawn(
            Path::new("nonexistent-learning-assistant-binary-xyz.exe"),
            &[],
        )
        .err()
        .expect("missing binary must fail");
        match err {
            Error::Io(e) => assert_eq!(e.raw_os_error(), Some(2)),
            other => panic!("expected IO error 2, got {other:?}"),
        }
    }
}
