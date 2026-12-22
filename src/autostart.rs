use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "wx-clipper";

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 登录自启时使用的完整命令行；只写当前用户的 HKCU\...\Run，不需要管理员权限。
pub fn command_line(exe: &Path, addr: &str, output: &Path) -> String {
    format!(
        "\"{}\" tray --addr {} --output \"{}\"",
        exe.display(),
        addr,
        output.display()
    )
}

pub fn expected_command(addr: &str, output: &Path) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|err| format!("找不到当前程序路径：{err}"))?;
    Ok(command_line(&exe, addr, output))
}

pub fn install(addr: &str, output: &Path) -> Result<String, String> {
    let command = expected_command(addr, output)?;
    let key_name = wide(RUN_KEY);
    let value_name = wide(VALUE_NAME);
    let data: Vec<u8> = command
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    unsafe {
        let mut key = HKEY::default();
        let code = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_name.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            None,
            &mut key,
            None,
        );
        if code != ERROR_SUCCESS {
            return Err(format!("无法打开当前用户的开机启动项：{}", code.0));
        }
        let code = RegSetValueExW(key, PCWSTR(value_name.as_ptr()), None, REG_SZ, Some(&data));
        let _ = RegCloseKey(key);
        if code != ERROR_SUCCESS {
            return Err(format!("无法保存登录自启：{}", code.0));
        }
    }
    Ok(command)
}

pub fn uninstall() -> Result<bool, String> {
    let key_name = wide(RUN_KEY);
    let value_name = wide(VALUE_NAME);
    unsafe {
        let mut key = HKEY::default();
        let code = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_name.as_ptr()),
            None,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            &mut key,
        );
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        if code != ERROR_SUCCESS {
            return Err(format!("无法打开当前用户的开机启动项：{}", code.0));
        }
        let code = RegDeleteValueW(key, PCWSTR(value_name.as_ptr()));
        let _ = RegCloseKey(key);
        if code == ERROR_SUCCESS {
            Ok(true)
        } else if code == ERROR_FILE_NOT_FOUND {
            Ok(false)
        } else {
            Err(format!("无法删除登录自启：{}", code.0))
        }
    }
}

pub fn current_command() -> Option<String> {
    let key_name = wide(RUN_KEY);
    let value_name = wide(VALUE_NAME);
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_name.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        let mut code = RegQueryValueExW(
            key,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        );
        if code != ERROR_SUCCESS || kind != REG_SZ || size < 2 {
            let _ = RegCloseKey(key);
            return None;
        }
        let mut buffer = vec![0u8; size as usize];
        code = RegQueryValueExW(
            key,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut kind),
            Some(buffer.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = RegCloseKey(key);
        if code != ERROR_SUCCESS {
            return None;
        }
        let units: Vec<u16> = buffer
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .take_while(|unit| *unit != 0)
            .collect();
        String::from_utf16(&units).ok()
    }
}

pub fn enabled_for(addr: &str, output: &Path) -> bool {
    match (current_command(), expected_command(addr, output)) {
        (Some(current), Ok(expected)) => current == expected,
        _ => false,
    }
}
