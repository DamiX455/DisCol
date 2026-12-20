//! Servidor exclusivamente local del ejemplo y de las pruebas de desconexión.
use std::{
    fs::File,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::Child,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE, HLOCAL, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_GROUPS,
            TOKEN_QUERY, TokenLogonSid,
        },
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
        System::{
            Com::CoCreateGuid,
            Pipes::*,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    },
    core::{HSTRING, PWSTR},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn user_acl() -> Result<HSTRING> {
    let mut token = HANDLE::default();
    // SAFETY: único pseudohandle del proceso actual, no requiere CloseHandle.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: proceso válido y salida de tamaño HANDLE.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token)? };
    // SAFETY: se transfiere la propiedad del token recién abierto.
    let _token = unsafe { OwnedHandle::from_raw_handle(token.0) };
    let mut storage = [0usize; 32];
    let mut len = 0;
    // SAFETY: storage tiene alineación de puntero y se pasa su tamaño en bytes.
    unsafe {
        GetTokenInformation(
            token,
            TokenLogonSid,
            Some(storage.as_mut_ptr().cast()),
            size_of_val(&storage) as u32,
            &mut len,
        )?
    };
    if (len as usize) < size_of::<TOKEN_GROUPS>() {
        return Err("TokenLogonSid truncado".into());
    }
    // SAFETY: TokenLogonSid devuelve TOKEN_GROUPS, completo y alineado en storage.
    let user = unsafe { &*storage.as_ptr().cast::<TOKEN_GROUPS>() };
    if user.GroupCount != 1 {
        return Err("falta el SID de inicio de sesión".into());
    }
    let mut text = PWSTR::null();
    // SAFETY: el SID del único grupo sigue respaldado por storage.
    unsafe { ConvertSidToStringSidW(user.Groups[0].Sid, &mut text)? };
    // SAFETY: la API devuelve una cadena UTF-16 terminada en cero, aún sin liberar.
    let sid = unsafe { text.to_string() };
    // SAFETY: ConvertSidToStringSidW transfiere un bloque de LocalAlloc.
    let _ = unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    Ok(HSTRING::from(format!("D:P(A;;GA;;;{})", sid?)))
}

pub struct Server {
    pub name: String,
    file: File,
}

impl Server {
    pub fn new() -> Result<Self> {
        // SAFETY: creación de GUID por valor, sin parámetros externos.
        let id = unsafe { CoCreateGuid()? };
        let name = format!("dl-capture-{id:?}");
        let path = HSTRING::from(format!(r"\\.\pipe\{name}"));
        let mut desc = PSECURITY_DESCRIPTOR::default();
        let acl = user_acl()?;
        // SAFETY: SDDL terminada en cero y descriptor de salida inicializado.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &acl,
                SDDL_REVISION_1,
                &mut desc,
                None,
            )?
        };
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: desc.0,
            bInheritHandle: false.into(),
        };
        // SAFETY: path, attrs y el descriptor se conservan hasta completar la creación.
        let handle = unsafe {
            CreateNamedPipeW(
                &path,
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS | PIPE_TYPE_BYTE | PIPE_NOWAIT,
                1,
                4096,
                65536,
                0,
                Some(&attrs),
            )
        };
        let file = if handle.is_invalid() {
            Err(windows::core::Error::from_thread())
        } else {
            // SAFETY: handle válido y propio, transferido al único File.
            Ok(unsafe { File::from_raw_handle(handle.0) })
        };
        // SAFETY: el descriptor procede de la conversión SDDL y ya no se usa.
        let _ = unsafe { LocalFree(Some(HLOCAL(desc.0))) };
        Ok(Self { name, file: file? })
    }

    #[cfg(test)]
    pub fn duplicate(&self) -> std::io::Result<File> {
        self.file.try_clone()
    }

    pub fn accept(self, child: &mut Child) -> Result<File> {
        let handle = HANDLE(self.file.as_raw_handle());
        let start = Instant::now();
        loop {
            // SAFETY: servidor síncrono en modo PIPE_NOWAIT, sin OVERLAPPED.
            match unsafe { ConnectNamedPipe(handle, None) } {
                Ok(()) => break,
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => break,
                Err(e) if e.code() == ERROR_PIPE_LISTENING.to_hresult() => {
                    if child.try_wait()?.is_some() || start.elapsed() > Duration::from_secs(5) {
                        return Err("el cliente no se conectó al pipe".into());
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let mut pid = 0;
        // SAFETY: pipe conectado y salida u32 válida.
        unsafe { GetNamedPipeClientProcessId(handle, &mut pid)? };
        if pid != child.id() {
            return Err("cliente de prueba inesperado".into());
        }
        // SAFETY: handle dúplex vivo, modo por valor prestado durante la llamada.
        unsafe { SetNamedPipeHandleState(handle, Some(&PIPE_WAIT), None, None)? };
        Ok(self.file)
    }
}

pub fn wait_exit(child: &mut Child) -> Result<Duration> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(format!("cliente terminó con {status}").into());
            }
            return Ok(start.elapsed());
        }
        thread::sleep(Duration::from_millis(5));
    }
    child.kill()?;
    child.wait()?;
    Err("el auxiliar tardó al menos 1 s en salir".into())
}
