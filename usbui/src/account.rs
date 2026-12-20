//! 本地服务账号的创建、密码、组与服务登录权（移植 0.2.7 `Services/AccountManager.cs`）。

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, HANDLE};
use windows_sys::Win32::NetworkManagement::NetManagement::{
    NetApiBufferFree, NetLocalGroupAddMembers, NetLocalGroupDelMembers, NetUserAdd,
    NetUserGetInfo, NetUserGetLocalGroups, NetUserSetInfo, LOCALGROUP_MEMBERS_INFO_3,
    LOCALGROUP_USERS_INFO_0, LG_INCLUDE_INDIRECT, NERR_Success, UF_DONT_EXPIRE_PASSWD,
    UF_PASSWD_CANT_CHANGE, UF_SCRIPT, USER_INFO_1, USER_INFO_1003, USER_PRIV_USER,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    LsaAddAccountRights, LsaClose, LsaNtStatusToWinError, LsaOpenPolicy, LSA_HANDLE,
    LSA_OBJECT_ATTRIBUTES, LSA_UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W,
    GRANT_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_NAME, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    LookupAccountNameW, LogonUserW, ACL, DACL_SECURITY_INFORMATION, LOGON32_LOGON,
    LOGON32_LOGON_NETWORK, LOGON32_LOGON_SERVICE, LOGON32_PROVIDER_DEFAULT,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};

use usbcore::config::data_directory;
use usbwin::sys::to_wide;

const ERROR_MEMBER_IN_ALIAS: u32 = 1378;
const POLICY_ALL_ACCESS: u32 = 0x000F_0FFF;
const FILE_SYSTEM_MODIFY: u32 = 0x0003_01BF;

fn machine_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

pub fn domain_account(account: &str) -> String {
    if account.contains('\\') {
        account.to_string()
    } else {
        format!("{}\\{}", machine_name(), account)
    }
}

pub fn user_part(account: &str) -> &str {
    match account.rfind('\\') {
        Some(index) => &account[index + 1..],
        None => account,
    }
}

/// 校验账号密码：先按网络登录试，失败再试服务登录（服务账号通常被禁止交互登录）。
pub fn validate_logon(account: &str, password: &str) -> Result<(), String> {
    let qualified = domain_account(account);
    let (domain, user) = match qualified.split_once('\\') {
        Some((domain, user)) => (domain.to_string(), user.to_string()),
        None => (machine_name(), qualified.clone()),
    };

    let user_wide = to_wide(&user);
    let domain_wide = to_wide(&domain);
    let password_wide = to_wide(password);

    let logon_types: [LOGON32_LOGON; 2] = [LOGON32_LOGON_NETWORK, LOGON32_LOGON_SERVICE];
    let mut last_error = 0u32;

    for logon_type in logon_types {
        let mut token: HANDLE = std::ptr::null_mut();
        let ok = unsafe {
            LogonUserW(
                user_wide.as_ptr(),
                domain_wide.as_ptr(),
                password_wide.as_ptr(),
                logon_type,
                LOGON32_PROVIDER_DEFAULT,
                &mut token,
            )
        };

        if ok != 0 {
            unsafe { CloseHandle(token) };
            return Ok(());
        }

        last_error = unsafe { GetLastError() };

        // 密码错/账号禁用/密码过期：换登录类型也没用。
        if matches!(last_error, 1326 | 1331 | 1907) {
            break;
        }
    }

    let message = match last_error {
        1326 => "账号或密码不正确。".to_string(),
        1331 => "该账号已被禁用。".to_string(),
        1907 => "该账号的密码已过期，请先改密。".to_string(),
        1385 => "该账号不允许以所需方式登录（可能被策略限制），请换一个账号或检查本地安全策略。".to_string(),
        other => format!("账号验证失败（错误 {other}）。"),
    };
    Err(message)
}

pub fn is_administrator(account: &str) -> bool {
    let user = to_wide(user_part(account));
    let mut buffer: *mut u8 = std::ptr::null_mut();
    let mut entries_read = 0u32;
    let mut total_entries = 0u32;

    let status = unsafe {
        NetUserGetLocalGroups(
            std::ptr::null(),
            user.as_ptr(),
            0,
            LG_INCLUDE_INDIRECT,
            &mut buffer,
            0,
            &mut entries_read,
            &mut total_entries,
        )
    };

    if status != NERR_Success || buffer.is_null() {
        return false;
    }

    let mut found = false;
    unsafe {
        let stride = size_of::<LOCALGROUP_USERS_INFO_0>();
        for index in 0..entries_read as usize {
            let info = std::ptr::read_unaligned(
                buffer.add(index * stride) as *const LOCALGROUP_USERS_INFO_0
            );
            if info.lgrui0_name.is_null() {
                continue;
            }
            let mut len = 0usize;
            while *info.lgrui0_name.add(len) != 0 {
                len += 1;
            }
            let name = String::from_utf16_lossy(std::slice::from_raw_parts(info.lgrui0_name, len));
            if name.eq_ignore_ascii_case("Administrators") {
                found = true;
                break;
            }
        }
        NetApiBufferFree(buffer as *const c_void);
    }
    found
}

pub fn password_never_expires(account: &str) -> bool {
    let user = to_wide(user_part(account));
    let mut buffer: *mut u8 = std::ptr::null_mut();
    let status = unsafe { NetUserGetInfo(std::ptr::null(), user.as_ptr(), 1, &mut buffer) };
    if status != NERR_Success || buffer.is_null() {
        return false;
    }

    let result = unsafe {
        let info = std::ptr::read_unaligned(buffer as *const USER_INFO_1);
        (info.usri1_flags & UF_DONT_EXPIRE_PASSWD) != 0
    };
    unsafe { NetApiBufferFree(buffer as *const c_void) };
    result
}

pub fn exists(account: &str) -> bool {
    let user = to_wide(user_part(account));
    let mut buffer: *mut u8 = std::ptr::null_mut();
    let status = unsafe { NetUserGetInfo(std::ptr::null(), user.as_ptr(), 1, &mut buffer) };
    if !buffer.is_null() {
        unsafe { NetApiBufferFree(buffer as *const c_void) };
    }
    status == NERR_Success
}

/// 不存在则创建（密码永不过期、不可改密），已存在则重置密码。
pub fn ensure_account(account: &str, password: &str) -> Result<(), String> {
    if exists(account) {
        return set_password(account, password);
    }

    let mut name = to_wide(account);
    let mut password_wide = to_wide(password);
    let mut comment = to_wide("USB 盘符自动管理服务专用账号");
    let mut home_dir = to_wide("");
    let mut script_path = to_wide("");

    let info = USER_INFO_1 {
        usri1_name: name.as_mut_ptr(),
        usri1_password: password_wide.as_mut_ptr(),
        usri1_password_age: 0,
        usri1_priv: USER_PRIV_USER,
        usri1_home_dir: home_dir.as_mut_ptr(),
        usri1_comment: comment.as_mut_ptr(),
        usri1_flags: UF_SCRIPT | UF_DONT_EXPIRE_PASSWD | UF_PASSWD_CANT_CHANGE,
        usri1_script_path: script_path.as_mut_ptr(),
    };

    let mut parameter_error = 0u32;
    let status = unsafe {
        NetUserAdd(
            std::ptr::null(),
            1,
            &info as *const _ as *const u8,
            &mut parameter_error,
        )
    };
    if status != NERR_Success {
        return Err(format!(
            "创建本地账号失败（NetUserAdd 返回 {status}，参数 {parameter_error}）"
        ));
    }
    Ok(())
}

pub fn set_password(account: &str, password: &str) -> Result<(), String> {
    let user = to_wide(account);
    let mut password_wide = to_wide(password);
    let info = USER_INFO_1003 {
        usri1003_password: password_wide.as_mut_ptr(),
    };
    let mut parameter_error = 0u32;
    let status = unsafe {
        NetUserSetInfo(
            std::ptr::null(),
            user.as_ptr(),
            1003,
            &info as *const _ as *const u8,
            &mut parameter_error,
        )
    };
    if status != NERR_Success {
        return Err(format!(
            "设置账号密码失败（NetUserSetInfo 返回 {status}，参数 {parameter_error}）"
        ));
    }
    Ok(())
}

pub fn ensure_administrators(account: &str) -> Result<(), String> {
    let mut member_name = to_wide(&domain_account(account));
    let member = LOCALGROUP_MEMBERS_INFO_3 {
        lgrmi3_domainandname: member_name.as_mut_ptr(),
    };
    let group = to_wide("Administrators");
    let status = unsafe {
        NetLocalGroupAddMembers(
            std::ptr::null(),
            group.as_ptr(),
            3,
            &member as *const _ as *const u8,
            1,
        )
    };
    if status == ERROR_MEMBER_IN_ALIAS {
        return Ok(());
    }
    if status != NERR_Success {
        return Err(format!("把账号加入 Administrators 失败（返回 {status}）"));
    }
    Ok(())
}

/// 保留与 0.2.7 `AccountManager.RemoveFromAdministrators` 对齐（当前流程未调用，后续卸载清理用）。
#[allow(dead_code)]
pub fn remove_from_administrators(account: &str) {
    let mut member_name = to_wide(&domain_account(account));
    let member = LOCALGROUP_MEMBERS_INFO_3 {
        lgrmi3_domainandname: member_name.as_mut_ptr(),
    };
    let group = to_wide("Administrators");
    unsafe {
        NetLocalGroupDelMembers(
            std::ptr::null(),
            group.as_ptr(),
            3,
            &member as *const _ as *const u8,
            1,
        );
    }
}

/// 授予“作为服务登录”（SeServiceLogonRight），重复授予无副作用。
pub fn grant_service_logon_right(account: &str) -> Result<(), String> {
    grant_rights(account, &["SeServiceLogonRight"])
}

/// 禁止该账号交互式登录（只对新建的服务专用账号使用）。
pub fn deny_interactive_logon(account: &str) -> Result<(), String> {
    grant_rights(
        account,
        &["SeDenyInteractiveLogonRight", "SeDenyRemoteInteractiveLogonRight"],
    )
}

fn lookup_sid(account: &str) -> Result<Vec<u8>, String> {
    let name = to_wide(&domain_account(account));
    let mut sid = vec![0u8; 1024];
    let mut sid_size = sid.len() as u32;
    let mut domain = vec![0u16; 256];
    let mut domain_size = domain.len() as u32;
    let mut use_type = 0i32;

    let ok = unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            name.as_ptr(),
            sid.as_mut_ptr() as *mut c_void,
            &mut sid_size,
            domain.as_mut_ptr(),
            &mut domain_size,
            &mut use_type,
        )
    };
    if ok == 0 {
        return Err(format!("找不到账号 {account} 的安全标识（SID）。"));
    }
    sid.truncate(sid_size as usize);
    Ok(sid)
}

pub fn grant_rights(account: &str, right_names: &[&str]) -> Result<(), String> {
    let sid = lookup_sid(account)?;

    let mut buffers: Vec<Vec<u16>> = right_names.iter().map(|name| to_wide(name)).collect();
    let rights: Vec<LSA_UNICODE_STRING> = buffers
        .iter_mut()
        .map(|buffer| {
            let len = buffer.len().saturating_sub(1); // 不含结尾 NUL
            LSA_UNICODE_STRING {
                Length: (len * 2) as u16,
                MaximumLength: (buffer.len() * 2) as u16,
                Buffer: buffer.as_mut_ptr(),
            }
        })
        .collect();

    let attributes = LSA_OBJECT_ATTRIBUTES {
        Length: size_of::<LSA_OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: std::ptr::null_mut(),
        ObjectName: std::ptr::null_mut(),
        Attributes: 0,
        SecurityDescriptor: std::ptr::null_mut(),
        SecurityQualityOfService: std::ptr::null_mut(),
    };

    let mut policy: LSA_HANDLE = 0;
    let status = unsafe {
        LsaOpenPolicy(
            std::ptr::null(),
            &attributes,
            POLICY_ALL_ACCESS,
            &mut policy,
        )
    };
    if status != 0 {
        let win_error = unsafe { LsaNtStatusToWinError(status) };
        return Err(format!("打开本地安全策略失败（错误 {win_error}）"));
    }

    let result = unsafe {
        let status = LsaAddAccountRights(
            policy,
            sid.as_ptr() as *mut c_void,
            rights.as_ptr(),
            rights.len() as u32,
        );
        LsaClose(policy);
        if status != 0 {
            Err(format!(
                "授予安全特权失败（错误 {}）",
                LsaNtStatusToWinError(status)
            ))
        } else {
            Ok(())
        }
    };
    result
}

/// 给数据目录加服务账号的 Modify 权限（ProgramData 由安装者创建）。
pub fn ensure_data_directory_acl(account: &str) -> Result<(), String> {
    let directory = data_directory();
    let logs = directory.join("logs");
    fs::create_dir_all(&logs).map_err(|error| format!("创建数据目录失败：{error}"))?;

    let path_wide = to_wide(&path_text(&directory));
    let mut trustee_name = to_wide(&domain_account(account));

    let mut old_dacl: *mut ACL = std::ptr::null_mut();
    let mut security_descriptor: *mut c_void = std::ptr::null_mut();

    let status = unsafe {
        GetNamedSecurityInfoW(
            path_wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut old_dacl,
            std::ptr::null_mut(),
            &mut security_descriptor,
        )
    };
    if status != 0 {
        return Err(format!("读取目录权限失败（错误 {status}）"));
    }

    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_SYSTEM_MODIFY,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_NAME,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: trustee_name.as_mut_ptr(),
        },
    };

    let mut new_dacl: *mut ACL = std::ptr::null_mut();
    let result = unsafe {
        let mut status = SetEntriesInAclW(1, &entry, old_dacl, &mut new_dacl);
        if status != 0 {
            Err(format!("构造目录权限失败（错误 {status}）"))
        } else {
            status = SetNamedSecurityInfoW(
                path_wide.as_ptr() as *mut u16,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                new_dacl,
                std::ptr::null(),
            );
            if status != 0 {
                Err(format!("设置目录权限失败（错误 {status}）"))
            } else {
                Ok(())
            }
        }
    };

    unsafe {
        if !new_dacl.is_null() {
            LocalFree(new_dacl as *mut c_void);
        }
        if !security_descriptor.is_null() {
            LocalFree(security_descriptor);
        }
    }
    result
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().to_string()
}
