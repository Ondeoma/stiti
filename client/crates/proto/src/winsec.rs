//! Windows のセキュリティ（ACL・持ち主・名前付きパイプの相手）. SDDL で書いた記述子を使う.
//!
//! - 状態のフォルダ・ログ: 継承を切り、SYSTEM と Administrators だけが使える DACL を付ける
//! - 名前付きパイプ: SYSTEM・Administrators（と、あればグループ stiti）だけを許す
//! - CLI・画面: つないだパイプの相手が、SYSTEM のサービスか管理者の権限のプロセスかを確かめる

use std::ffi::c_void;
use std::io;
use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
    SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation,
    IsWellKnownSid, LookupAccountNameW, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SID_NAME_USE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
    TokenElevation, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Security::{SidTypeAlias, SidTypeGroup};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::EventLog::{
    DeregisterEventSource, EVENTLOG_ERROR_TYPE, RegisterEventSourceW, ReportEventW,
};
use windows_sys::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::System::WindowsProgramming::GetComputerNameW;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};

/// フォルダ: 持ち主は Administrators. SYSTEM・Administrators だけ（中のものにも継承）. 上からの継承は切る
const DIR_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
/// ファイル: 同じ（継承の印なし）
const FILE_SDDL: &str = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// SDDL から作ったセキュリティ記述子（落とすと解放する）
pub struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub fn from_sddl(sddl: &str) -> io::Result<Descriptor> {
        let w = wide(sddl);
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: w は NUL で終わる. sd は成功したら LocalFree で解放する（Drop）
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                w.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Descriptor(sd))
    }

    /// 名前付きパイプなどに渡す SECURITY_ATTRIBUTES（この記述子より長く使わない）
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }

    fn dacl(&self) -> io::Result<*mut ACL> {
        let (mut present, mut defaulted) = (0, 0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: self.0 は正しい記述子
        if unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(dacl)
    }

    fn owner(&self) -> io::Result<PSID> {
        let mut owner: PSID = std::ptr::null_mut();
        let mut defaulted = 0;
        // SAFETY: self.0 は正しい記述子
        if unsafe { GetSecurityDescriptorOwner(self.0, &mut owner, &mut defaulted) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(owner)
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: ConvertStringSecurityDescriptorToSecurityDescriptorW が LocalAlloc したもの
        unsafe {
            LocalFree(self.0);
        }
    }
}

/// フォルダ・ファイルを、SYSTEM と Administrators だけが使えるようにする（継承を切る）
pub fn protect(path: &Path, dir: bool) -> io::Result<()> {
    set_descriptor(path, &Descriptor::from_sddl(if dir { DIR_SDDL } else { FILE_SDDL })?)
}

/// 記述子の持ち主と DACL（継承を切る）を付ける. 持ち主を変えられないときは DACL だけ
fn set_descriptor(path: &Path, sd: &Descriptor) -> io::Result<()> {
    let dacl = sd.dacl()?;
    let owner = sd.owner()?;
    let p = wide_path(path);
    let dacl_info = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
    // SAFETY: p は NUL で終わる. owner・dacl は sd の中を指し、sd はこの関数の間は生きている
    let r = unsafe {
        SetNamedSecurityInfoW(
            p.as_ptr(),
            SE_FILE_OBJECT,
            dacl_info | OWNER_SECURITY_INFORMATION,
            owner,
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    if r == ERROR_SUCCESS {
        return Ok(());
    }
    // 持ち主を変えられないとき（権限が足りない）は、DACL だけを付ける
    // SAFETY: 上と同じ
    let r = unsafe {
        SetNamedSecurityInfoW(
            p.as_ptr(),
            SE_FILE_OBJECT,
            dacl_info,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    if r == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(r as i32)) }
}

/// 持ち主が SYSTEM か Administrators か
pub fn owner_is_admin(path: &Path) -> io::Result<bool> {
    let p = wide_path(path);
    let mut owner: PSID = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: p は NUL で終わる. sd は LocalFree で解放する. owner は sd の中を指す
    let r = unsafe {
        GetNamedSecurityInfoW(
            p.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if r != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(r as i32));
    }
    let ok = is_admin_sid(owner);
    // SAFETY: GetNamedSecurityInfoW が確保したもの
    unsafe {
        LocalFree(sd);
    }
    Ok(ok)
}

fn is_admin_sid(sid: PSID) -> bool {
    // SAFETY: sid は正しい SID を指す
    unsafe { IsWellKnownSid(sid, WinLocalSystemSid) != 0 || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 }
}

/// ローカルのグループの SID（文字列）. なければ None
pub fn group_sid(name: &str) -> Option<String> {
    let n = wide(name);
    let mut sid = vec![0u8; 256];
    let mut sid_len = sid.len() as u32;
    let mut dom = vec![0u16; 256];
    let mut dom_len = dom.len() as u32;
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: バッファの大きさを渡している
    let ok = unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            n.as_ptr(),
            sid.as_mut_ptr() as PSID,
            &mut sid_len,
            dom.as_mut_ptr(),
            &mut dom_len,
            &mut kind,
        )
    };
    // この機械のローカルのグループだけを使う（ドメインの同じ名前の利用者・グループは使わない）
    let domain = String::from_utf16_lossy(&dom[..dom_len as usize]);
    if ok == 0 || !(kind == SidTypeAlias || kind == SidTypeGroup) || !domain.eq_ignore_ascii_case(&computer_name()?) {
        return None;
    }
    let mut s: *mut u16 = std::ptr::null_mut();
    // SAFETY: sid は上で埋めた SID. s は LocalFree で解放する
    if unsafe { ConvertSidToStringSidW(sid.as_mut_ptr() as PSID, &mut s) } == 0 {
        return None;
    }
    // SAFETY: s は NUL で終わる文字列
    let out = unsafe {
        let len = (0..).take_while(|&i| *s.add(i) != 0).count();
        let r = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
        LocalFree(s as *mut c_void);
        r
    };
    Some(out)
}

/// ローカルの API の名前付きパイプの記述子: SYSTEM・Administrators と、あればグループ `group`.
/// グループには読み書き（FILE_GENERIC_READ | FILE_WRITE_DATA = 0x12019b）だけを許す. GW（FILE_CREATE_PIPE_INSTANCE を含む）
/// を許すと、パイプのサーバー側の口を作ってなりすませるため
pub fn pipe_descriptor(group: &str) -> io::Result<Descriptor> {
    let extra = group_sid(group).map(|s| format!("(A;;0x12019b;;;{s})")).unwrap_or_default();
    Descriptor::from_sddl(&format!("D:P(A;;GA;;;SY)(A;;GA;;;BA){extra}"))
}

/// パイプの相手（サーバー）が、SYSTEM か管理者の権限で動いているか
pub fn pipe_server_is_trusted(pipe: &impl std::os::windows::io::AsRawHandle) -> io::Result<bool> {
    let mut pid = 0u32;
    // SAFETY: pipe は開いているパイプ（借りている間は閉じられない）
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle() as HANDLE, &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 開いたハンドルは閉じる
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut token: HANDLE = std::ptr::null_mut();
        let ok = OpenProcessToken(proc, TOKEN_QUERY, &mut token);
        CloseHandle(proc);
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let r = token_is_trusted(token);
        CloseHandle(token);
        r
    }
}

/// SAFETY: token は TOKEN_QUERY で開いたトークン
unsafe fn token_is_trusted(token: HANDLE) -> io::Result<bool> {
    let mut buf = vec![0u8; 512];
    let mut len = 0u32;
    // SAFETY: バッファの大きさを渡している
    if unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut len) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: TokenUser は TOKEN_USER を返す（buf は十分大きく、並びは u8 だが read_unaligned で読む）
    let user: TOKEN_USER = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const TOKEN_USER) };
    // SAFETY: user.User.Sid は buf の中を指す
    if unsafe { IsWellKnownSid(user.User.Sid, WinLocalSystemSid) } != 0 {
        return Ok(true);
    }
    let mut el = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
    // SAFETY: el の大きさを渡している
    if unsafe { GetTokenInformation(token, TokenElevation, &mut el as *mut _ as *mut c_void, size, &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(el.TokenIsElevated != 0)
}

/// この機械の名前（NetBIOS 名）
fn computer_name() -> Option<String> {
    let mut buf = vec![0u16; 64];
    let mut len = buf.len() as u32;
    // SAFETY: バッファの大きさを渡している
    if unsafe { GetComputerNameW(buf.as_mut_ptr(), &mut len) } == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// DLL を、実行ファイルのフォルダと System32 からだけ読む（カレントフォルダや PATH の DLL を読まない）
pub fn restrict_dll_search() {
    // SAFETY: 引数を渡すだけ
    unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
}

fn known_folder(id: &windows_sys::core::GUID) -> io::Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut p: *mut u16 = std::ptr::null_mut();
    // SAFETY: p は CoTaskMemFree で解放する
    let hr = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as u32, std::ptr::null_mut(), &mut p) };
    if hr < 0 {
        return Err(io::Error::other(format!("フォルダの場所が分かりません（{hr:#x}）")));
    }
    // SAFETY: p は NUL で終わる文字列
    let s = unsafe {
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        let s = std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, len));
        CoTaskMemFree(p as *const c_void);
        s
    };
    Ok(s.into())
}

/// %ProgramFiles%（環境変数ではなく、OS に聞く）
pub fn program_files() -> io::Result<std::path::PathBuf> {
    known_folder(&FOLDERID_ProgramFiles)
}

/// %ProgramData%（環境変数ではなく、OS に聞く）
pub fn program_data() -> io::Result<std::path::PathBuf> {
    known_folder(&FOLDERID_ProgramData)
}

/// System32 のフォルダ（環境変数ではなく、OS に聞く）
pub fn system_dir() -> io::Result<std::path::PathBuf> {
    let mut buf = vec![0u16; 512];
    // SAFETY: バッファの大きさを渡している
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(String::from_utf16_lossy(&buf[..n]).into())
}

/// プログラムのフォルダ: SYSTEM・Administrators は全部、利用者（Users）は読む・動かすだけ. 上からの継承は切る
const PROGRAM_DIR_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

/// プログラムのフォルダ（%ProgramFiles%\stiti）に ACL を付ける（利用者は CLI を動かせる）
pub fn protect_program_dir(path: &Path) -> io::Result<()> {
    set_descriptor(path, &Descriptor::from_sddl(PROGRAM_DIR_SDDL)?)
}

/// Windows のイベントログ（Application）に書く（ログのファイルを開けないときに使う）
pub fn event_log_error(source: &str, msg: &str) {
    let src = wide(source);
    let text = wide(msg);
    // SAFETY: どちらも NUL で終わる. ハンドルは閉じる
    unsafe {
        let h = RegisterEventSourceW(std::ptr::null(), src.as_ptr());
        if h.is_null() {
            return;
        }
        let strings = [text.as_ptr()];
        ReportEventW(h, EVENTLOG_ERROR_TYPE, 0, 1, std::ptr::null_mut(), 1, 0, strings.as_ptr(), std::ptr::null());
        DeregisterEventSource(h);
    }
}
