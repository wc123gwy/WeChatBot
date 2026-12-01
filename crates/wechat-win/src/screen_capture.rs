use serde::Serialize;
use werc_domain::{AppError, AppResult};

#[derive(Clone, Debug, Serialize)]
pub struct ScreenCaptureWindow {
    pub minimized: bool,
    pub state: ScreenCaptureState,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenCaptureState {
    NotRestricted,
    MonitorOnly,
    Excluded,
    Unknown,
    ReadFailed,
}

#[derive(Serialize)]
pub struct ScreenCaptureRepair {
    pub protected_processes: usize,
    pub repaired_windows: usize,
    pub windows: Vec<ScreenCaptureWindow>,
}

#[cfg(windows)]
struct RestrictedTarget {
    process_id: u32,
    window: isize,
}

#[cfg(windows)]
struct DelayedImportHook {
    process_id: u32,
    iat_slot: usize,
    stub: usize,
    original: usize,
}

#[cfg(windows)]
fn scan() -> AppResult<(
    Vec<(u32, isize)>,
    Vec<ScreenCaptureWindow>,
    Vec<RestrictedTarget>,
)> {
    use std::mem::size_of;
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_NO_MORE_FILES, GetLastError, HWND, INVALID_HANDLE_VALUE, LPARAM,
        },
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowDisplayAffinity, GetWindowThreadProcessId, IsIconic,
            IsWindowVisible, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WDA_NONE,
        },
    };

    #[derive(Default)]
    struct Scan {
        wechat_pids: Vec<u32>,
        windows: Vec<ScreenCaptureWindow>,
        visible: Vec<(u32, isize)>,
        restricted: Vec<RestrictedTarget>,
    }

    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
        let scan = unsafe { &mut *(data as *mut Scan) };
        let mut pid = 0;
        if unsafe { IsWindowVisible(hwnd) == 0 || GetWindowThreadProcessId(hwnd, &mut pid) == 0 }
            || !scan.wechat_pids.contains(&pid)
        {
            return 1;
        }
        let mut value = 0;
        let state = if unsafe { GetWindowDisplayAffinity(hwnd, &mut value) } == 0 {
            ScreenCaptureState::ReadFailed
        } else {
            match value {
                WDA_NONE => ScreenCaptureState::NotRestricted,
                WDA_MONITOR => {
                    scan.restricted.push(RestrictedTarget {
                        process_id: pid,
                        window: hwnd as isize,
                    });
                    ScreenCaptureState::MonitorOnly
                }
                WDA_EXCLUDEFROMCAPTURE => {
                    scan.restricted.push(RestrictedTarget {
                        process_id: pid,
                        window: hwnd as isize,
                    });
                    ScreenCaptureState::Excluded
                }
                _ => ScreenCaptureState::Unknown,
            }
        };
        scan.visible.push((pid, hwnd as isize));
        scan.windows.push(ScreenCaptureWindow {
            minimized: unsafe { IsIconic(hwnd) != 0 },
            state,
        });
        1
    }

    let unavailable = || {
        AppError::new(
            "SCREEN_CAPTURE_CHECK_FAILED",
            "Windows 暂时无法检查微信窗口，请重试",
        )
    };
    let mut scan = Scan::default();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(unavailable());
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..std::mem::zeroed()
        };
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            let end = entry
                .szExeFile
                .iter()
                .position(|&value| value == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            if name.eq_ignore_ascii_case("Weixin.exe") || name.eq_ignore_ascii_case("WeChat.exe") {
                scan.wechat_pids.push(entry.th32ProcessID);
            }
            more = Process32NextW(snapshot, &mut entry);
        }
        let result = GetLastError();
        CloseHandle(snapshot);
        if result != ERROR_NO_MORE_FILES {
            return Err(unavailable());
        }
        if !scan.wechat_pids.is_empty()
            && EnumWindows(Some(visit), &mut scan as *mut Scan as LPARAM) == 0
        {
            return Err(unavailable());
        }
    }
    Ok((scan.visible, scan.windows, scan.restricted))
}

#[cfg(windows)]
pub fn read() -> AppResult<Vec<ScreenCaptureWindow>> {
    scan().map(|(_, windows, _)| windows)
}

#[cfg(windows)]
pub fn repair() -> AppResult<ScreenCaptureRepair> {
    use std::collections::BTreeMap;

    let (visible, _, restricted) = scan()?;
    let mut windows_by_process = BTreeMap::new();
    for (process_id, window) in visible {
        windows_by_process.entry(process_id).or_insert(window);
    }
    if windows_by_process.is_empty() {
        return Err(AppError::new(
            "WECHAT_NOT_RUNNING",
            "请先打开并登录微信，再修复远程画面",
        ));
    }

    let mut hooks = Vec::with_capacity(windows_by_process.len());
    for (process_id, window) in &windows_by_process {
        let unresolved = find_delayed_import_hook(*process_id)?;
        if unresolved.stub == 0 {
            // Resolve USER32's delayed import before wrapping it. Otherwise the
            // delay loader can overwrite the patched slot after the first call.
            call_remote_window_affinity(*process_id, *window, 0, unresolved.iat_slot)?;
        }
        hooks.push(install_delayed_import_hook(*process_id)?);
    }
    let mut repaired_windows = 0usize;
    for target in restricted {
        clear_capture_restriction(target.process_id, target.window)?;
        repaired_windows += 1;
    }

    // Force Weixin to call the patched import with 0x11. The resulting affinity
    // must remain zero, proving that later login/window transitions are covered.
    for hook in &hooks {
        let window = windows_by_process
            .get(&hook.process_id)
            .copied()
            .ok_or_else(AppError::internal)?;
        verify_persistent_hook(hook, window)?;
    }

    Ok(ScreenCaptureRepair {
        protected_processes: hooks.len(),
        repaired_windows,
        windows: read()?,
    })
}

#[cfg(windows)]
fn install_delayed_import_hook(process_id: u32) -> AppResult<DelayedImportHook> {
    let hook = find_delayed_import_hook(process_id)?;
    if hook.stub == 0 {
        install_hook_at_iat(hook)
    } else {
        Ok(hook)
    }
}

#[cfg(windows)]
fn read_remote_bytes(
    process: *mut std::ffi::c_void,
    address: usize,
    size: usize,
) -> AppResult<Vec<u8>> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    let mut bytes = vec![0u8; size];
    let mut read = 0usize;
    if unsafe {
        ReadProcessMemory(
            process,
            address as *const std::ffi::c_void,
            bytes.as_mut_ptr().cast(),
            size,
            &mut read,
        )
    } == 0
        || read != size
    {
        return Err(win32_error("无法读取微信进程模块数据"));
    }
    Ok(bytes)
}

#[cfg(windows)]
fn read_remote_u64(process: *mut std::ffi::c_void, address: usize) -> AppResult<u64> {
    let bytes = read_remote_bytes(process, address, 8)?;
    Ok(u64::from_le_bytes(
        bytes.try_into().map_err(|_| AppError::internal())?,
    ))
}

#[cfg(windows)]
fn find_delayed_import_hook(process_id: u32) -> AppResult<DelayedImportHook> {
    use std::mem::size_of;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW,
                TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32,
            },
            Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ},
        },
    };

    let snapshot =
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, process_id) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(win32_error("无法读取微信进程模块"));
    }
    let mut entry = MODULEENTRY32W {
        dwSize: size_of::<MODULEENTRY32W>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    let mut module = None;
    let mut more = unsafe { Module32FirstW(snapshot, &mut entry) };
    while more != 0 {
        let end = entry
            .szModule
            .iter()
            .position(|&value| value == 0)
            .unwrap_or(entry.szModule.len());
        let name = String::from_utf16_lossy(&entry.szModule[..end]);
        if name.eq_ignore_ascii_case("Weixin.dll") || name.eq_ignore_ascii_case("WeChatWin.dll") {
            module = Some((entry.modBaseAddr as usize, entry.modBaseSize as usize));
            break;
        }
        more = unsafe { Module32NextW(snapshot, &mut entry) };
    }
    let last_error = unsafe { GetLastError() };
    unsafe { CloseHandle(snapshot) };
    if module.is_none() && last_error != ERROR_NO_MORE_FILES {
        return Err(win32_error("读取微信进程模块失败"));
    }
    let Some((base, size)) = module else {
        return Err(AppError::new(
            "WECHAT_CAPTURE_IMPORT_NOT_FOUND",
            "当前微信进程没有主模块",
        ));
    };

    let process =
        unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, process_id) };
    if process.is_null() {
        return Err(win32_error("无法读取微信主模块"));
    }
    let result = find_delayed_import_hook_in_module(process, process_id, base, size);
    unsafe { CloseHandle(process) };
    result
}

#[cfg(windows)]
fn find_delayed_import_hook_in_module(
    process: *mut std::ffi::c_void,
    process_id: u32,
    base: usize,
    module_size: usize,
) -> AppResult<DelayedImportHook> {
    let dos = read_remote_bytes(process, base, 64)?;
    if dos.get(..2) != Some(b"MZ") {
        return Err(AppError::new(
            "WECHAT_CAPTURE_IMPORT_NOT_FOUND",
            "微信模块格式无效",
        ));
    }
    let pe_offset = u32::from_le_bytes(
        dos[0x3c..0x40]
            .try_into()
            .map_err(|_| AppError::internal())?,
    ) as usize;
    let pe = read_remote_bytes(
        process,
        base.checked_add(pe_offset).ok_or_else(AppError::internal)?,
        128,
    )?;
    if pe.get(..4) != Some(b"PE\0\0") {
        return Err(AppError::new(
            "WECHAT_CAPTURE_IMPORT_NOT_FOUND",
            "微信 PE 头无效",
        ));
    }
    let optional_size =
        u16::from_le_bytes(pe[20..22].try_into().map_err(|_| AppError::internal())?) as usize;
    let optional_offset = 24usize;
    let optional = read_remote_bytes(
        process,
        base.checked_add(pe_offset + optional_offset)
            .ok_or_else(AppError::internal)?,
        optional_size,
    )?;
    let magic = u16::from_le_bytes(
        optional
            .get(..2)
            .ok_or_else(AppError::internal)?
            .try_into()
            .map_err(|_| AppError::internal())?,
    );
    let image_base = match magic {
        0x20b => u64::from_le_bytes(
            optional
                .get(24..32)
                .ok_or_else(AppError::internal)?
                .try_into()
                .map_err(|_| AppError::internal())?,
        ),
        0x10b => u32::from_le_bytes(
            optional
                .get(28..32)
                .ok_or_else(AppError::internal)?
                .try_into()
                .map_err(|_| AppError::internal())?,
        ) as u64,
        _ => {
            return Err(AppError::new(
                "WECHAT_CAPTURE_IMPORT_NOT_FOUND",
                "微信模块位数不受支持",
            ));
        }
    };
    let directory_offset = if magic == 0x20b { 112 } else { 96 };
    let delay_offset = directory_offset + 13 * 8;
    let delay_rva = u32::from_le_bytes(
        optional
            .get(delay_offset..delay_offset + 4)
            .ok_or_else(AppError::internal)?
            .try_into()
            .map_err(|_| AppError::internal())?,
    ) as usize;
    let delay_size = u32::from_le_bytes(
        optional
            .get(delay_offset + 4..delay_offset + 8)
            .ok_or_else(AppError::internal)?
            .try_into()
            .map_err(|_| AppError::internal())?,
    ) as usize;
    if delay_rva == 0 || delay_size == 0 || delay_size > 64 * 1024 {
        return Err(AppError::new(
            "WECHAT_CAPTURE_IMPORT_NOT_FOUND",
            "微信没有可用的延迟导入表",
        ));
    }
    let descriptors = read_remote_bytes(
        process,
        base.checked_add(delay_rva).ok_or_else(AppError::internal)?,
        delay_size,
    )?;

    for (descriptor_index, descriptor) in descriptors.chunks_exact(32).enumerate() {
        if descriptor_index >= 128 || descriptor.iter().all(|value| *value == 0) {
            break;
        }
        let attrs = u32::from_le_bytes(
            descriptor[0..4]
                .try_into()
                .map_err(|_| AppError::internal())?,
        );
        let field = |offset: usize| -> AppResult<u32> {
            Ok(u32::from_le_bytes(
                descriptor
                    .get(offset..offset + 4)
                    .ok_or_else(AppError::internal)?
                    .try_into()
                    .map_err(|_| AppError::internal())?,
            ))
        };
        let raw = |offset: usize| -> AppResult<u64> {
            let value = field(offset)? as u64;
            Ok(if attrs & 1 != 0 {
                value
            } else {
                value.wrapping_sub(image_base)
            })
        };
        let name_rva = raw(4)?;
        let iat_rva = raw(12)?;
        let int_rva = raw(16)?;
        if name_rva as usize >= module_size {
            continue;
        }
        let string_address = base
            .checked_add(name_rva as usize)
            .ok_or_else(AppError::internal)?;
        let module_name_bytes = read_remote_bytes(process, string_address, 32)?;
        // Weixin's delay-load table can mix UTF-16 and single-byte module
        // names. Decode each descriptor according to its leading bytes.
        let looks_utf16 = module_name_bytes
            .chunks_exact(2)
            .take(12)
            .filter(|pair| pair[1] == 0 && pair[0].is_ascii())
            .count()
            >= 6;
        let module_name_end = if looks_utf16 {
            module_name_bytes
                .windows(2)
                .position(|pair| pair == [0, 0])
                .unwrap_or(module_name_bytes.len().saturating_sub(1))
        } else {
            module_name_bytes
                .iter()
                .position(|value| *value == 0)
                .ok_or_else(|| {
                    AppError::new(
                        "WECHAT_CAPTURE_IMPORT_INVALID",
                        "当前微信延迟导入模块名格式不受支持",
                    )
                })?
        };
        let module_name = if looks_utf16 {
            String::from_utf16_lossy(
                &module_name_bytes[..module_name_end]
                    .chunks_exact(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect::<Vec<_>>(),
            )
        } else {
            String::from_utf8_lossy(&module_name_bytes[..module_name_end]).into_owned()
        };
        if !module_name.eq_ignore_ascii_case("user32.dll") {
            continue;
        }
        let int_address = base
            .checked_add(int_rva as usize)
            .ok_or_else(AppError::internal)?;
        let iat_start = base
            .checked_add(iat_rva as usize)
            .ok_or_else(AppError::internal)?;
        for index in 0..4096usize {
            let value = read_remote_u64(process, int_address + index * 8)?;
            if value == 0 {
                break;
            }
            if value & 0x8000_0000_0000_0000 != 0 {
                continue;
            }
            let import_name_rva = value & 0x7fff_ffff;
            if import_name_rva as usize >= module_size {
                continue;
            }
            // A delay-load INT thunk points at IMAGE_IMPORT_BY_NAME, whose
            // first two bytes are the ordinal hint. The ASCII export name
            // starts after that hint.
            let import_name_address = base
                .checked_add(import_name_rva as usize)
                .and_then(|address| address.checked_add(2))
                .ok_or_else(|| {
                    AppError::new(
                        "WECHAT_CAPTURE_IMPORT_INVALID",
                        "当前微信延迟导入名称地址无效",
                    )
                })?;
            let name_bytes = read_remote_bytes(process, import_name_address, 96)?;
            let Some(end) = name_bytes.iter().position(|value| *value == 0) else {
                continue;
            };
            if &name_bytes[..end] != b"SetWindowDisplayAffinity" {
                continue;
            }
            let iat_slot = iat_start
                .checked_add(index * 8)
                .ok_or_else(AppError::internal)?;
            let current = read_remote_u64(process, iat_slot)? as usize;
            if current == 0 {
                return Err(AppError::new(
                    "WECHAT_CAPTURE_REPAIR_FAILED",
                    "微信窗口导入尚未解析",
                ));
            }
            let mut original = current;
            let mut stub = 0usize;
            if let Ok(stub_code) = read_remote_bytes(process, current, 18) {
                if stub_code[0..2] == [0x48, 0xb8]
                    && stub_code[10..] == [0x83, 0xfa, 0x11, 0x75, 0x02, 0x31, 0xd2, 0xff, 0xe0]
                {
                    original = usize::try_from(u64::from_le_bytes(
                        stub_code[2..10]
                            .try_into()
                            .map_err(|_| AppError::internal())?,
                    ))
                    .map_err(|_| AppError::internal())?;
                    stub = current;
                }
            }
            return Ok(DelayedImportHook {
                process_id,
                iat_slot,
                stub,
                original,
            });
        }
    }
    Err(AppError::new(
        "WECHAT_CAPTURE_IMPORT_NOT_FOUND",
        "当前微信没有可修复的 USER32 延迟导入",
    ))
}

#[cfg(windows)]
fn install_hook_at_iat(hook: DelayedImportHook) -> AppResult<DelayedImportHook> {
    use std::{ffi::c_void, mem::size_of, ptr::null};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::{
            Diagnostics::Debug::{FlushInstructionCache, WriteProcessMemory},
            Memory::{
                MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAllocEx,
                VirtualFreeEx, VirtualProtectEx,
            },
            Threading::{
                OpenProcess, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION,
                PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
            },
        },
    };

    let process = unsafe {
        OpenProcess(
            PROCESS_CREATE_THREAD
                | PROCESS_QUERY_INFORMATION
                | PROCESS_VM_OPERATION
                | PROCESS_VM_READ
                | PROCESS_VM_WRITE,
            0,
            hook.process_id,
        )
    };
    if process.is_null() {
        return Err(win32_error("无法打开微信进程"));
    }
    let mut code = Vec::with_capacity(18);
    code.extend_from_slice(&[0x48, 0xb8]);
    code.extend_from_slice(&(hook.original as u64).to_le_bytes());
    code.extend_from_slice(&[0x83, 0xfa, 0x11, 0x75, 0x02, 0x31, 0xd2, 0xff, 0xe0]);
    let stub = unsafe {
        VirtualAllocEx(
            process,
            null(),
            code.len(),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    };
    if stub.is_null() {
        unsafe { CloseHandle(process) };
        return Err(win32_error("无法在微信进程分配持久修复代码"));
    }
    let mut written = 0usize;
    if unsafe {
        WriteProcessMemory(
            process,
            stub,
            code.as_ptr().cast(),
            code.len(),
            &mut written,
        )
    } == 0
        || written != code.len()
    {
        unsafe {
            VirtualFreeEx(process, stub, 0, MEM_RELEASE);
            CloseHandle(process);
        }
        return Err(win32_error("无法写入微信持久修复代码"));
    }
    let mut old = 0u32;
    if unsafe {
        VirtualProtectEx(
            process,
            hook.iat_slot as *mut c_void,
            size_of::<usize>(),
            PAGE_EXECUTE_READWRITE,
            &mut old,
        )
    } == 0
    {
        unsafe {
            VirtualFreeEx(process, stub, 0, MEM_RELEASE);
            CloseHandle(process);
        }
        return Err(win32_error("无法修改微信导入槽"));
    }
    let stub_address = stub as u64;
    let iat_written = unsafe {
        WriteProcessMemory(
            process,
            hook.iat_slot as *mut c_void,
            (&stub_address as *const u64).cast(),
            size_of::<u64>(),
            &mut written,
        )
    } != 0
        && written == size_of::<u64>();
    let mut ignored = 0u32;
    let restored = unsafe {
        VirtualProtectEx(
            process,
            hook.iat_slot as *mut c_void,
            size_of::<usize>(),
            old,
            &mut ignored,
        )
    } != 0;
    if !iat_written || !restored {
        unsafe {
            VirtualFreeEx(process, stub, 0, MEM_RELEASE);
            CloseHandle(process);
        }
        return Err(win32_error("无法启用微信持久修复"));
    }
    let flushed = unsafe { FlushInstructionCache(process, stub, code.len()) } != 0;
    let installed = read_remote_u64(process, hook.iat_slot)? as usize;
    unsafe { CloseHandle(process) };
    if !flushed || installed != stub as usize {
        return Err(AppError::new(
            "WECHAT_CAPTURE_REPAIR_FAILED",
            "微信窗口导入槽校验失败",
        ));
    }
    Ok(DelayedImportHook {
        stub: stub as usize,
        ..hook
    })
}

#[cfg(windows)]
fn call_remote_window_affinity(
    process_id: u32,
    window: isize,
    affinity: u32,
    iat_slot: usize,
) -> AppResult<()> {
    use std::{
        ffi::c_void,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::{
            Diagnostics::Debug::{FlushInstructionCache, WriteProcessMemory},
            Memory::{
                MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAllocEx,
                VirtualFreeEx,
            },
            Threading::{
                CreateRemoteThread, GetExitCodeThread, OpenProcess, PROCESS_CREATE_THREAD,
                PROCESS_QUERY_INFORMATION, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
                WaitForSingleObject,
            },
        },
    };

    let process = unsafe {
        OpenProcess(
            PROCESS_CREATE_THREAD
                | PROCESS_QUERY_INFORMATION
                | PROCESS_VM_OPERATION
                | PROCESS_VM_READ
                | PROCESS_VM_WRITE,
            0,
            process_id,
        )
    };
    if process.is_null() {
        return Err(win32_error("无法打开微信进程"));
    }
    let mut code = Vec::with_capacity(36);
    code.extend_from_slice(&[0x48, 0x83, 0xec, 0x28, 0x48, 0xb9]);
    code.extend_from_slice(&window.to_le_bytes());
    code.push(0xba);
    code.extend_from_slice(&affinity.to_le_bytes());
    code.extend_from_slice(&[0x48, 0xa1]);
    code.extend_from_slice(&(iat_slot as u64).to_le_bytes());
    code.extend_from_slice(&[0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0xc3]);
    let remote = unsafe {
        VirtualAllocEx(
            process,
            null(),
            code.len(),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    };
    if remote.is_null() {
        unsafe { CloseHandle(process) };
        return Err(win32_error("无法在微信进程分配验证代码"));
    }
    let mut written = 0usize;
    let wrote = unsafe {
        WriteProcessMemory(
            process,
            remote,
            code.as_ptr().cast(),
            code.len(),
            &mut written,
        )
    } != 0
        && written == code.len();
    if !wrote || unsafe { FlushInstructionCache(process, remote, code.len()) } == 0 {
        unsafe {
            VirtualFreeEx(process, remote, 0, MEM_RELEASE);
            CloseHandle(process);
        }
        return Err(win32_error("无法写入微信窗口验证代码"));
    }
    let start: unsafe extern "system" fn(*mut c_void) -> u32 =
        unsafe { std::mem::transmute(remote) };
    let thread =
        unsafe { CreateRemoteThread(process, null(), 0, Some(start), null_mut(), 0, null_mut()) };
    if thread.is_null() {
        unsafe {
            VirtualFreeEx(process, remote, 0, MEM_RELEASE);
            CloseHandle(process);
        }
        return Err(win32_error("微信未允许启动窗口验证线程"));
    }
    let wait = unsafe { WaitForSingleObject(thread, 5_000) };
    let mut result = 0u32;
    let read_result = unsafe { GetExitCodeThread(thread, &mut result) };
    unsafe {
        CloseHandle(thread);
        VirtualFreeEx(process, remote, 0, MEM_RELEASE);
        CloseHandle(process);
    }
    if wait != WAIT_OBJECT_0 {
        return Err(AppError::new(
            "WECHAT_CAPTURE_REPAIR_TIMEOUT",
            "微信窗口修复超时，请重新检测后重试",
        ));
    }
    if read_result == 0 || result != 1 {
        return Err(AppError::new(
            "WECHAT_CAPTURE_REPAIR_FAILED",
            "微信拒绝执行窗口捕获修复",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn verify_persistent_hook(hook: &DelayedImportHook, window: isize) -> AppResult<()> {
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{GetWindowDisplayAffinity, WDA_NONE},
    };
    call_remote_window_affinity(hook.process_id, window, 0x11, hook.iat_slot)?;
    let mut affinity = 0u32;
    if unsafe { GetWindowDisplayAffinity(window as HWND, &mut affinity) } == 0 {
        return Err(win32_error("无法读取修复后的微信窗口状态"));
    }
    if affinity != WDA_NONE {
        return Err(AppError::new(
            "WECHAT_CAPTURE_REPAIR_FAILED",
            "微信仍在使用远程画面捕获限制",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn clear_capture_restriction(process_id: u32, window: isize) -> AppResult<()> {
    let hook = find_delayed_import_hook(process_id)?;
    if hook.stub == 0 {
        return Err(AppError::new(
            "WECHAT_CAPTURE_REPAIR_FAILED",
            "微信持久修复尚未生效",
        ));
    }
    call_remote_window_affinity(process_id, window, 0, hook.iat_slot)
}
#[cfg(windows)]
fn win32_error(message: &str) -> AppError {
    use windows_sys::Win32::Foundation::GetLastError;
    let code = unsafe { GetLastError() };
    AppError::new(
        "WECHAT_CAPTURE_REPAIR_FAILED",
        &format!("{message}（Windows {code}）"),
    )
}

#[cfg(not(windows))]
pub fn read() -> AppResult<Vec<ScreenCaptureWindow>> {
    Err(AppError::new(
        "SCREEN_CAPTURE_UNSUPPORTED",
        "微信画面检测仅支持 Windows",
    ))
}

#[cfg(not(windows))]
pub fn repair() -> AppResult<ScreenCaptureRepair> {
    Err(AppError::new(
        "SCREEN_CAPTURE_UNSUPPORTED",
        "微信画面修复仅支持 Windows",
    ))
}

#[cfg(all(windows, test))]
#[test]
#[ignore = "requires a logged-in WeChat desktop window"]
fn live_repair_installs_persistent_capture_hook() {
    let result = repair().expect("repair live WeChat capture restriction");
    assert!(result.protected_processes > 0);
    assert!(result.windows.iter().all(|window| !matches!(
        window.state,
        ScreenCaptureState::Excluded | ScreenCaptureState::MonitorOnly
    )));
}
