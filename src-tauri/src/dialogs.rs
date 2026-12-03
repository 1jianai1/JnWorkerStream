//! Windows 文件/文件夹选择框（P2f 补：键位页「浏览」）。
//!
//! 不引入 `rfd`/`tauri-plugin-dialog`（离线环境拉不到新 crate），直接用
//! `comdlg32!GetOpenFileNameW` 与 `shell32!SHBrowseForFolderW`。
//! 两者都是阻塞式模态对话框，只在命令线程调用，不碰 `Core` 锁。

#![cfg(windows)]

use std::ffi::c_void;
use std::ptr;

#[repr(C)]
struct OpenFileNameW {
    struct_size: u32,
    hwnd_owner: isize,
    instance: isize,
    filter: *const u16,
    custom_filter: *mut u16,
    max_custom_filter: u32,
    filter_index: u32,
    file: *mut u16,
    max_file: u32,
    file_title: *mut u16,
    max_file_title: u32,
    initial_dir: *const u16,
    title: *const u16,
    flags: u32,
    file_offset: u16,
    file_extension: u16,
    default_ext: *const u16,
    custom_data: isize,
    hook: isize,
    template_name: *const u16,
    reserved: *mut c_void,
    reserved2: u32,
    flags_ex: u32,
}

#[repr(C)]
struct BrowseInfoW {
    hwnd_owner: isize,
    pidl_root: *mut c_void,
    display_name: *mut u16,
    title: *const u16,
    flags: u32,
    callback: isize,
    param: isize,
    image: i32,
}

#[link(name = "comdlg32")]
extern "system" {
    fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn SHBrowseForFolderW(info: *mut BrowseInfoW) -> *mut c_void;
    fn SHGetPathFromIDListW(pidl: *const c_void, path: *mut u16) -> i32;
    fn DragQueryFileW(drop: *mut c_void, index: u32, file: *mut u16, length: u32) -> u32;
}

#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(owner: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn IsClipboardFormatAvailable(format: u32) -> i32;
    fn GetClipboardData(format: u32) -> *mut c_void;
}

#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(pointer: *mut c_void);
    fn OleInitialize(reserved: *mut c_void) -> i32;
    fn OleUninitialize();
}

const OFN_EXPLORER: u32 = 0x0008_0000;
const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
const OFN_NOCHANGEDIR: u32 = 0x0000_0008;

const BIF_RETURNONLYFSDIRS: u32 = 0x0000_0001;
const BIF_EDITBOX: u32 = 0x0000_0010;
const BIF_NEWDIALOGSTYLE: u32 = 0x0000_0040;

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn filter_for(kind: &str) -> Vec<u16> {
    let (label, patterns) = match kind {
        "script" => (
            "脚本 (*.ps1; *.cmd; *.bat; *.exe)",
            "*.ps1;*.cmd;*.bat;*.exe",
        ),
        "launch" => (
            "程序 / 快捷方式 (*.exe; *.lnk; *.bat; *.cmd; *.ps1)",
            "*.exe;*.lnk;*.bat;*.cmd;*.ps1",
        ),
        _ => ("所有文件 (*.*)", "*.*"),
    };
    let mut text = String::new();
    text.push_str(label);
    text.push('\0');
    text.push_str(patterns);
    text.push('\0');
    text.push_str("所有文件 (*.*)");
    text.push('\0');
    text.push_str("*.*");
    text.push('\0');
    text.push('\0');
    wide(&text)
}

/// 选择一个文件；取消返回 `None`。
pub fn pick_file(kind: &str, owner: isize) -> Result<Option<String>, String> {
    let title = if kind == "script" {
        wide("选择脚本")
    } else {
        wide("选择程序或文件")
    };
    let filter = filter_for(kind);
    let mut buffer = vec![0u16; 32_768];

    let mut ofn = OpenFileNameW {
        struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: owner,
        instance: 0,
        filter: filter.as_ptr(),
        custom_filter: ptr::null_mut(),
        max_custom_filter: 0,
        filter_index: 1,
        file: buffer.as_mut_ptr(),
        max_file: buffer.len() as u32,
        file_title: ptr::null_mut(),
        max_file_title: 0,
        initial_dir: ptr::null(),
        title: title.as_ptr(),
        flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        file_offset: 0,
        file_extension: 0,
        default_ext: ptr::null(),
        custom_data: 0,
        hook: 0,
        template_name: ptr::null(),
        reserved: ptr::null_mut(),
        reserved2: 0,
        flags_ex: 0,
    };

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return Ok(None);
    }
    let end = buffer.iter().position(|ch| *ch == 0).unwrap_or(buffer.len());
    Ok(Some(String::from_utf16_lossy(&buffer[..end])))
}

/// 选择一个文件夹（`openPath` 用）；取消返回 `None`。
pub fn pick_folder(owner: isize) -> Result<Option<String>, String> {
    let title = wide("选择要打开的文件夹");
    let mut display = vec![0u16; 260];
    let mut info = BrowseInfoW {
        hwnd_owner: owner,
        pidl_root: ptr::null_mut(),
        display_name: display.as_mut_ptr(),
        title: title.as_ptr(),
        flags: BIF_RETURNONLYFSDIRS | BIF_EDITBOX | BIF_NEWDIALOGSTYLE,
        callback: 0,
        param: 0,
        image: 0,
    };

    // BIF_NEWDIALOGSTYLE 需要 OLE；失败就不 uninitialize（例如线程已是别的 Apartment）。
    let ole = unsafe { OleInitialize(ptr::null_mut()) };
    let pidl = unsafe { SHBrowseForFolderW(&mut info) };
    if pidl.is_null() {
        if ole >= 0 {
            unsafe { OleUninitialize() };
        }
        return Ok(None);
    }

    let mut path = vec![0u16; 32_768];
    let ok = unsafe { SHGetPathFromIDListW(pidl, path.as_mut_ptr()) } != 0;
    unsafe { CoTaskMemFree(pidl) };
    if ole >= 0 {
        unsafe { OleUninitialize() };
    }
    if !ok {
        return Err("无法解析所选文件夹路径".to_string());
    }
    let end = path.iter().position(|ch| *ch == 0).unwrap_or(path.len());
    Ok(Some(String::from_utf16_lossy(&path[..end])))
}

/// 读剪贴板里的第一个文件路径（资源管理器 `Ctrl+C` 后可用）。
///
/// 管理员运行的上位机无法接收来自普通资源管理器的拖放（UIPI），这是替代入口。
pub fn clipboard_file_path() -> Result<Option<String>, String> {
    const CF_HDROP: u32 = 15;

    let mut opened = false;
    for _ in 0..10 {
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if !opened {
        return Err("无法打开剪贴板".to_string());
    }

    let result = (|| {
        if unsafe { IsClipboardFormatAvailable(CF_HDROP) } == 0 {
            return Ok(None);
        }
        let handle = unsafe { GetClipboardData(CF_HDROP) };
        if handle.is_null() {
            return Ok(None);
        }
        let needed = unsafe { DragQueryFileW(handle, 0, ptr::null_mut(), 0) };
        if needed == 0 {
            return Ok(None);
        }
        let mut buffer = vec![0u16; needed as usize + 1];
        let written = unsafe {
            DragQueryFileW(handle, 0, buffer.as_mut_ptr(), buffer.len() as u32)
        };
        if written == 0 {
            return Ok(None);
        }
        Ok(Some(String::from_utf16_lossy(&buffer[..written as usize])))
    })();

    unsafe { CloseClipboard() };
    result
}
