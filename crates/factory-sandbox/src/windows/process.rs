//! Win32 process launch and lifetime. Only the three child-side pipe handles are inherited.
use super::{filesystem::Access, unavailable, wide};
use crate::proc::{DEFAULT_MAX_OUTPUT_BYTES, read_bounded};
use factory_core::{SandboxError, SandboxedCommand};
use std::{
    ffi::OsStr,
    io,
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::Path,
    process::{ExitStatus, Output},
    ptr::{null, null_mut},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_INSUFFICIENT_BUFFER, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        CreateWellKnownSid, DuplicateToken, EqualSid, GetTokenInformation, SECURITY_ATTRIBUTES,
        SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, SecurityIdentification,
        TOKEN_APPCONTAINER_INFORMATION, TOKEN_DUPLICATE, TOKEN_QUERY, TokenAppContainerSid,
        WinCapabilityInternetClientSid,
    },
    Storage::FileSystem::{CreateFileW, OPEN_EXISTING},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW,
            TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

const DRAIN_GRACE: Duration = Duration::from_secs(2);

pub(super) fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: callers transfer ownership of a newly returned Win32 handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

pub(super) struct Job(Option<OwnedHandle>);

impl Job {
    pub(super) fn new() -> Result<Self, SandboxError> {
        // SAFETY: null attributes and name create a private, non-inheritable job handle.
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })
            .map_err(|e| unavailable("create Windows Job Object", e))?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the handle is valid and the supplied structure matches the information class.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(unavailable(
                "set Windows Job Object limits",
                io::Error::last_os_error(),
            ));
        }
        Ok(Self(Some(job)))
    }

    fn assign(&self, process: &OwnedHandle) -> Result<(), SandboxError> {
        let job = self
            .0
            .as_ref()
            .ok_or_else(|| unavailable("assign Windows Job Object", "job closed"))?;
        // SAFETY: both handles remain valid, and the child is still suspended.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: assignment failed, so there is no job guard for this suspended process.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            return Err(unavailable("assign Windows Job Object", error));
        }
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(job) = self.0.take() {
            // SAFETY: the job is still open. Closing its last handle also terminates members.
            unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Attributes {
    storage: Vec<usize>,
}

impl Attributes {
    fn new(count: u32) -> Result<Self, SandboxError> {
        let mut bytes = 0;
        // SAFETY: the documented sizing call accepts a null attribute list.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut bytes) };
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || bytes == 0 {
            return Err(unavailable("size Windows startup attributes", error));
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        // SAFETY: storage is aligned and at least as large as requested by the sizing call.
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), count, 0, &mut bytes)
        } == 0
        {
            return Err(unavailable(
                "initialize Windows startup attributes",
                io::Error::last_os_error(),
            ));
        }
        Ok(Self { storage })
    }

    fn raw(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.storage.as_mut_ptr().cast()
    }

    // The caller keeps each value alive until after process creation and attribute list deletion.
    unsafe fn set<T>(&mut self, key: u32, value: &T) -> Result<(), SandboxError> {
        // SAFETY: the list is initialized and key and value match as required by the caller.
        if unsafe {
            UpdateProcThreadAttribute(
                self.raw(),
                0,
                key as usize,
                std::ptr::from_ref(value).cast(),
                size_of_val(value),
                null_mut(),
                null_mut(),
            )
        } == 0
        {
            return Err(unavailable(
                "set Windows startup attribute",
                io::Error::last_os_error(),
            ));
        }
        Ok(())
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the initialized list is still backed by storage.
        unsafe { DeleteProcThreadAttributeList(self.raw()) };
    }
}

struct Pipe {
    server: NamedPipeServer,
    child: OwnedHandle,
}

impl Pipe {
    async fn new(child_reads: bool) -> io::Result<Self> {
        let name = format!(r"\\.\pipe\factory-{}", uuid::Uuid::new_v4());
        let name_wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let server = ServerOptions::new()
            .access_inbound(!child_reads)
            .access_outbound(child_reads)
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)?;
        let child = {
            let attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: null_mut(),
                bInheritHandle: 1,
            };
            // SAFETY: the name is terminated, and the attributes make only this endpoint inheritable.
            owned(unsafe {
                CreateFileW(
                    name_wide.as_ptr(),
                    if child_reads {
                        GENERIC_READ
                    } else {
                        GENERIC_WRITE
                    },
                    0,
                    &attrs,
                    OPEN_EXISTING,
                    0,
                    null_mut(),
                )
            })?
        };
        server.connect().await?;
        Ok(Self { server, child })
    }
}

// Windows passes one string. Match the MSVC argv convention for quotes and backslashes.
fn quote(arg: &OsStr, line: &mut Vec<u16>) -> Result<(), SandboxError> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    if !arg.encode_wide().any(|c| matches!(c, 0 | 9 | 32 | QUOTE)) && !arg.is_empty() {
        line.extend(arg.encode_wide());
        return Ok(());
    }
    line.push(QUOTE);
    let mut slashes = 0;
    for c in arg.encode_wide() {
        match c {
            0 => {
                return Err(SandboxError::Policy(
                    "NUL in Windows command argument".into(),
                ));
            }
            BACKSLASH => slashes += 1,
            _ => {
                if c == QUOTE {
                    slashes = slashes * 2 + 1;
                }
                line.extend(std::iter::repeat_n(BACKSLASH, slashes));
                slashes = 0;
                line.push(c);
            }
        }
    }
    line.extend(std::iter::repeat_n(BACKSLASH, slashes * 2));
    line.push(QUOTE);
    Ok(())
}

fn environment(command: &SandboxedCommand) -> Result<Vec<u16>, SandboxError> {
    let mut entries: Vec<_> = command
        .env
        .iter()
        .map(|(k, v)| (k.to_uppercase(), v))
        .collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut block = Vec::new();
    let mut previous = "";
    for (key, value) in &entries {
        if key.is_empty() || key == previous || key.contains(['=', '\0']) || value.contains('\0') {
            return Err(SandboxError::Policy(format!(
                "invalid or duplicate Windows environment key {key:?}"
            )));
        }
        block.extend(
            key.encode_utf16()
                .chain([b'=' as u16])
                .chain(value.encode_utf16())
                .chain([0]),
        );
        previous = key;
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

fn spawn(
    access: &Access,
    job: &Job,
    program: &Path,
    command: &SandboxedCommand,
    handles: [HANDLE; 3],
) -> Result<OwnedHandle, SandboxError> {
    let program_wide = wide(program.as_os_str())?;
    let cwd = wide(command.cwd.as_os_str())?;
    let mut line = Vec::new();
    quote(program.as_os_str(), &mut line)?;
    for arg in &command.args {
        line.push(b' ' as u16);
        quote(OsStr::new(arg), &mut line)?;
    }
    line.push(0);
    let env = environment(command)?;

    let mut capability_storage = [0u32; 17]; // SECURITY_MAX_SID_SIZE bytes, DWORD-aligned.
    let mut capability = SID_AND_ATTRIBUTES::default();
    let mut security = SECURITY_CAPABILITIES {
        AppContainerSid: access.profile.sid(),
        ..Default::default()
    };
    if access.profile.outbound {
        let mut bytes = size_of_val(&capability_storage) as u32;
        let sid = capability_storage.as_mut_ptr().cast();
        // SAFETY: the aligned buffer has the maximum size of a SID.
        if unsafe {
            CreateWellKnownSid(WinCapabilityInternetClientSid, null_mut(), sid, &mut bytes)
        } == 0
        {
            return Err(unavailable(
                "create internetClient capability SID",
                io::Error::last_os_error(),
            ));
        }
        capability.Sid = sid;
        capability.Attributes = 4; // SE_GROUP_ENABLED
        security.Capabilities = &mut capability;
        security.CapabilityCount = 1;
    }

    let mut attributes = Attributes::new(2)?;
    // SAFETY: these values have the layouts required for their keys and outlive the list.
    unsafe {
        attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &security)?;

        attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
    }
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of_val(&startup) as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        startup.StartupInfo.hStdInput,
        startup.StartupInfo.hStdOutput,
        startup.StartupInfo.hStdError,
    ] = handles;
    startup.lpAttributeList = attributes.raw();
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: all buffers are terminated and live, the command line is mutable, and STARTUPINFOEXW
    // has STARTUPINFOW as its first member. No child instructions execute before job assignment.
    if unsafe {
        CreateProcessW(
            program_wide.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut info,
        )
    } == 0
    {
        return Err(unavailable(
            "create suspended AppContainer process",
            io::Error::last_os_error(),
        ));
    }
    let process = owned(info.hProcess)?;
    job.assign(&process)?;
    let thread = owned(info.hThread)?;
    verify_appcontainer(&process, access)?;
    // SAFETY: the initial thread belongs to the process successfully assigned to the job.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(unavailable(
            "resume AppContainer process",
            io::Error::last_os_error(),
        ));
    }
    Ok(process)
}

fn verify_appcontainer(process: &OwnedHandle, access: &Access) -> Result<(), SandboxError> {
    let mut token = null_mut();
    // SAFETY: process is valid, and token points to writable handle storage.
    if unsafe {
        OpenProcessToken(
            process.as_raw_handle(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut token,
        )
    } == 0
    {
        return Err(unavailable(
            "query AppContainer process token",
            io::Error::last_os_error(),
        ));
    }
    let token = owned(token)?;
    // TOKEN_APPCONTAINER_INFORMATION contains a pointer to a SID stored in the same buffer.
    let mut information = [0usize; 32];
    let mut bytes = 0;
    // SAFETY: the buffer is aligned for the token info structure and can hold a maximum-sized SID.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenAppContainerSid,
            information.as_mut_ptr().cast(),
            size_of_val(&information) as u32,
            &mut bytes,
        )
    } == 0
    {
        return Err(unavailable(
            "query AppContainer package SID",
            io::Error::last_os_error(),
        ));
    }
    // SAFETY: the query populated the structure; a non-AppContainer token returns a null SID.
    let matches = unsafe {
        let sid = (*information
            .as_ptr()
            .cast::<TOKEN_APPCONTAINER_INFORMATION>())
        .TokenAppContainer;
        !sid.is_null() && EqualSid(sid, access.profile.sid()) != 0
    };
    if !matches {
        return Err(unavailable(
            "verify AppContainer process token",
            "child package SID did not match",
        ));
    }
    let mut restricted_token = null_mut();
    // SAFETY: the process token has TOKEN_DUPLICATE, and the out parameter is writable.
    if unsafe {
        DuplicateToken(
            token.as_raw_handle(),
            SecurityIdentification,
            &mut restricted_token,
        )
    } == 0
    {
        return Err(unavailable(
            "duplicate AppContainer token for access checks",
            io::Error::last_os_error(),
        ));
    }
    access.verify(&owned(restricted_token)?)
}

async fn wait(process: &OwnedHandle) -> io::Result<ExitStatus> {
    loop {
        // SAFETY: the process handle remains open, and zero timeout never blocks.
        match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => {
                let mut code = 0;
                // SAFETY: process has exited, and the output points to a DWORD.
                if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                return Ok(ExitStatus::from_raw(code));
            }
            WAIT_TIMEOUT => tokio::time::sleep(Duration::from_millis(10)).await,
            _ => return Err(io::Error::last_os_error()),
        }
    }
}

pub(super) async fn run(
    access: &Access,
    program: &Path,
    mut command: SandboxedCommand,
) -> Result<Output, SandboxError> {
    let (stdin, stdout, stderr) =
        tokio::try_join!(Pipe::new(true), Pipe::new(false), Pipe::new(false))?;
    let mut job = Job::new()?;
    let process = spawn(
        access,
        &job,
        program,
        &command,
        [
            stdin.child.as_raw_handle(),
            stdout.child.as_raw_handle(),
            stderr.child.as_raw_handle(),
        ],
    )?;
    let Pipe {
        server: mut input,
        child: stdin_handle,
    } = stdin;
    let Pipe {
        server: out,
        child: stdout_handle,
    } = stdout;
    let Pipe {
        server: err,
        child: stderr_handle,
    } = stderr;
    drop((stdin_handle, stdout_handle, stderr_handle));

    let leader = tokio::time::timeout(command.timeout, wait(&process));
    tokio::pin!(leader);
    let io = async move {
        let stdin = async move {
            if let Some(bytes) = command.stdin.take() {
                // A child may exit without reading all of stdin.
                let _ = input.write_all(&bytes).await;
            }
            drop(input);
        };
        let (stdout, stderr, ()) = tokio::join!(
            read_bounded(out, DEFAULT_MAX_OUTPUT_BYTES),
            read_bounded(err, DEFAULT_MAX_OUTPUT_BYTES),
            stdin,
        );
        (stdout, stderr)
    };
    tokio::pin!(io);
    let status = tokio::select! {
        result = &mut leader => {
            let status = result.map_err(|_| SandboxError::Timeout)??;
            job.stop();
            let (stdout, stderr) = tokio::time::timeout(DRAIN_GRACE, io).await
                .map_err(|_| io::Error::other("Windows sandbox stdio did not close after job exit"))?;
            return Ok(Output { status, stdout, stderr });
        }
        (stdout, stderr) = &mut io => {
            let status = leader.await.map_err(|_| SandboxError::Timeout)??;
            Ok(Output { status, stdout, stderr })
        }
    };
    job.stop();
    status
}
