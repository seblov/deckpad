//! Windows APO microphone injection installer, uninstaller, and status helper.

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use std::path::{Path, PathBuf};

#[derive(Debug, Subcommand)]
pub enum ApoCommand {
    /// Show whether DeckPad Windows APO is registered and which microphones have it attached.
    Status,
    /// Register `deckpad_win_apo.dll` and attach it to active Windows microphone capture endpoints (requires Administrator).
    Install {
        /// Optional path to `deckpad_win_apo.dll` (defaults to the DLL beside `deckpad-cli.exe`).
        #[arg(long)]
        dll: Option<PathBuf>,
        /// Optional microphone name or endpoint GUID substring to target (defaults to all active capture endpoints).
        #[arg(long)]
        device: Option<String>,
        /// Skip restarting the Windows Audio service (`Audiosrv`) after modifying registry keys.
        #[arg(long)]
        no_restart_audio: bool,
        /// Optional file path to write status/error output (used by elevated GUI launches).
        #[arg(long)]
        log_file: Option<PathBuf>,
    },
    /// Restore original microphone `FxProperties`, unregister `deckpad_win_apo.dll`, and restart Windows Audio (requires Administrator).
    Uninstall {
        /// Skip restarting the Windows Audio service (`Audiosrv`) after modifying registry keys.
        #[arg(long)]
        no_restart_audio: bool,
        /// Optional file path to write status/error output (used by elevated GUI launches).
        #[arg(long)]
        log_file: Option<PathBuf>,
    },
}

pub fn run_apo_command(cmd: ApoCommand) -> Result<()> {
    #[cfg(not(windows))]
    {
        let _ = cmd;
        bail!("Windows APO mic injection commands are only supported on Windows");
    }
    #[cfg(windows)]
    {
        windows_apo::run(cmd)
    }
}

#[cfg(windows)]
mod windows_apo {
    use super::*;
    use deckpad_win_apo::registry::{
        ApoRegistrationSpec, FxMode, RegValue, RegistryStore, WindowsRegistry, install_endpoint_fx,
        is_apo_registered_on_system, read_endpoint_fx_snapshot, register_apo, restore_endpoint_fx,
        unregister_apo,
    };
    const WINDOWS_AUDIO_KEY: &str = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Audio";
    const DISABLE_PROTECTED_AUDIO_DG: &str = "DisableProtectedAudioDG";
    use deckpad_win_apo::DECKPAD_APO_CLSID;
    use std::process::Command;

    #[derive(Debug, Clone)]
    struct CaptureEndpoint {
        guid: String,
        name: String,
    }

    pub fn run(cmd: ApoCommand) -> Result<()> {
        match cmd {
            ApoCommand::Status => status(),
            ApoCommand::Install {
                dll,
                device,
                no_restart_audio,
                log_file,
            } => {
                let res = install(dll, device, no_restart_audio);
                if let Some(path) = log_file {
                    let msg = match &res {
                        Ok(summary) => format!("OK: {summary}\n"),
                        Err(err) => format!("ERROR: {err:#}\n"),
                    };
                    let _ = std::fs::write(path, msg);
                }
                res.map(|_| ())
            }
            ApoCommand::Uninstall {
                no_restart_audio,
                log_file,
            } => {
                let res = uninstall(no_restart_audio);
                if let Some(path) = log_file {
                    let msg = match &res {
                        Ok(summary) => format!("OK: {summary}\n"),
                        Err(err) => format!("ERROR: {err:#}\n"),
                    };
                    let _ = std::fs::write(path, msg);
                }
                res.map(|_| ())
            }
        }
    }

    fn resolve_apo_dll(override_path: Option<PathBuf>) -> Result<PathBuf> {
        if let Some(path) = override_path {
            if path.is_file() {
                return Ok(path);
            }
            bail!("APO DLL not found at {}", path.display());
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let candidate = dir.join("deckpad_win_apo.dll");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        let cwd_candidate = PathBuf::from("deckpad_win_apo.dll");
        if cwd_candidate.is_file() {
            return Ok(cwd_candidate);
        }
        bail!(
            "Could not locate deckpad_win_apo.dll next to deckpad-cli.exe. Pass --dll <path> explicitly."
        )
    }

    fn list_active_capture_endpoints() -> Vec<CaptureEndpoint> {
        let script = r#"
$cap = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture'
Get-ChildItem $cap -ErrorAction SilentlyContinue | ForEach-Object {
    $state = (Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue).DeviceState
    if ($state -eq 1) {
        $props = Get-ItemProperty (Join-Path $_.PSPath 'Properties') -ErrorAction SilentlyContinue
        $dev = $props.'{b3f8fa53-0004-438e-9003-51a46e139bfc},6'
        $desc = $props.'{a45c254e-df1c-4efd-8020-67d146a850e0},2'
        $label = if ($desc -and $dev) { "$desc ($dev)" } elseif ($desc) { "$desc" } else { "$dev" }
        Write-Output "$($_.PSChildName)`t$label"
    }
}
"#;
        let Ok(output) = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
        else {
            return Vec::new();
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        stdout
            .lines()
            .filter_map(|line| {
                let (guid, name) = line.split_once('\t')?;
                let guid = guid.trim();
                if guid.is_empty() {
                    return None;
                }
                Some(CaptureEndpoint {
                    guid: guid.to_string(),
                    name: name.trim().to_string(),
                })
            })
            .collect()
    }

    /// Grant Administrators full control on `MMDevices\Audio\Capture\{guid}\FxProperties`
    /// (which Windows normally restricts to `TrustedInstaller`).
    ///
    /// Uses native `advapi32` `AdjustTokenPrivileges` (`SeTakeOwnershipPrivilege` +
    /// `SeRestorePrivilege`) and `SetNamedSecurityInfoW` so we never need `KEY_WRITE`
    /// before taking ownership and updating the DACL.
    fn ensure_fx_key_writable(guid: &str) -> Result<()> {
        let clean_guid: String = guid
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '{' | '}' | '-'))
            .collect();
        let parent_path = format!(
            r"MACHINE\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture\{clean_guid}"
        );
        let fx_path = format!(r"{parent_path}\FxProperties");
        let props_path = format!(r"{parent_path}\Properties");
        win_reg_acl::grant_admins_full_control(&parent_path)?;
        // FxProperties and Properties are both TrustedInstaller-owned; grant Admins
        // full control on both so install_endpoint_fx can write FxProperties and
        // clear PKEY_AudioEndpoint_Disable_SysFx in Properties.
        win_reg_acl::grant_admins_full_control_if_exists(&fx_path)?;
        win_reg_acl::grant_admins_full_control_if_exists(&props_path)?;
        Ok(())
    }

    #[allow(unsafe_code)]
    mod win_reg_acl {
        use anyhow::{Result, bail};
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;

        type Handle = *mut c_void;
        type PsId = *mut c_void;
        type Pacl = *mut c_void;

        const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
        const TOKEN_QUERY: u32 = 0x0008;
        const SE_PRIVILEGE_ENABLED: u32 = 0x0000_0002;
        const SE_REGISTRY_KEY: u32 = 4;
        const OWNER_SECURITY_INFORMATION: u32 = 0x0000_0001;
        const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
        const KEY_ALL_ACCESS: u32 = 0x000F_003F;
        const SET_ACCESS: u32 = 2;
        const SUB_CONTAINERS_AND_OBJECTS_INHERIT: u32 = 0x3;
        const TRUSTEE_IS_SID: u32 = 0;
        const TRUSTEE_IS_WELL_KNOWN_GROUP: u32 = 5;
        const WIN_BUILTIN_ADMINISTRATORS_SID: u32 = 26;
        const ERROR_SUCCESS: u32 = 0;
        const ERROR_FILE_NOT_FOUND: u32 = 2;

        #[repr(C)]
        struct Luid {
            low_part: u32,
            high_part: i32,
        }

        #[repr(C)]
        struct LuidAndAttributes {
            luid: Luid,
            attributes: u32,
        }

        #[repr(C)]
        struct TokenPrivileges {
            privilege_count: u32,
            privileges: [LuidAndAttributes; 1],
        }

        #[repr(C)]
        struct TrusteeW {
            p_multiple_trustee: *mut TrusteeW,
            multiple_trustee_operation: u32,
            trustee_form: u32,
            trustee_type: u32,
            ptstr_name: *mut c_void,
        }

        #[repr(C)]
        struct ExplicitAccessW {
            grf_access_permissions: u32,
            grf_access_mode: u32,
            grf_inheritance: u32,
            trustee: TrusteeW,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> Handle;
            fn CloseHandle(h: Handle) -> i32;
            fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        }

        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn OpenProcessToken(
                process_handle: Handle,
                desired_access: u32,
                token_handle: *mut Handle,
            ) -> i32;
            fn LookupPrivilegeValueW(
                lp_system_name: *const u16,
                lp_name: *const u16,
                lp_luid: *mut Luid,
            ) -> i32;
            fn AdjustTokenPrivileges(
                token_handle: Handle,
                disable_all: i32,
                new_state: *const TokenPrivileges,
                buffer_length: u32,
                previous_state: *mut c_void,
                return_length: *mut u32,
            ) -> i32;
            fn CreateWellKnownSid(
                well_known_sid_type: u32,
                domain_sid: PsId,
                p_sid: PsId,
                cb_sid: *mut u32,
            ) -> i32;
            fn GetNamedSecurityInfoW(
                p_object_name: *const u16,
                object_type: u32,
                security_info: u32,
                ppsid_owner: *mut PsId,
                ppsid_group: *mut PsId,
                pp_dacl: *mut Pacl,
                pp_sacl: *mut Pacl,
                pp_security_descriptor: *mut *mut c_void,
            ) -> u32;
            fn SetEntriesInAclW(
                c_count_of_explicit_entries: u32,
                p_list_of_explicit_entries: *const ExplicitAccessW,
                old_acl: Pacl,
                new_acl: *mut Pacl,
            ) -> u32;
            fn SetNamedSecurityInfoW(
                p_object_name: *const u16,
                object_type: u32,
                security_info: u32,
                psid_owner: PsId,
                psid_group: PsId,
                p_dacl: Pacl,
                p_sacl: Pacl,
            ) -> u32;
        }

        fn wide_z(s: &str) -> Vec<u16> {
            std::ffi::OsStr::new(s)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        }

        fn enable_privilege(name: &str) {
            unsafe {
                let mut token: Handle = ptr::null_mut();
                if OpenProcessToken(
                    GetCurrentProcess(),
                    TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                    &mut token,
                ) == 0
                {
                    return;
                }
                let mut luid = Luid {
                    low_part: 0,
                    high_part: 0,
                };
                let name_w = wide_z(name);
                if LookupPrivilegeValueW(ptr::null(), name_w.as_ptr(), &mut luid) != 0 {
                    let tp = TokenPrivileges {
                        privilege_count: 1,
                        privileges: [LuidAndAttributes {
                            luid,
                            attributes: SE_PRIVILEGE_ENABLED,
                        }],
                    };
                    let _ = AdjustTokenPrivileges(
                        token,
                        0,
                        &tp,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                }
                CloseHandle(token);
            }
        }

        fn builtin_admins_sid() -> Result<Vec<u8>> {
            let mut size: u32 = 68;
            let mut buf = vec![0u8; size as usize];
            let ok = unsafe {
                CreateWellKnownSid(
                    WIN_BUILTIN_ADMINISTRATORS_SID,
                    ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if ok == 0 {
                bail!("CreateWellKnownSid(Administrators) failed");
            }
            buf.truncate(size as usize);
            Ok(buf)
        }

        pub fn grant_admins_full_control(object_path: &str) -> Result<()> {
            grant_impl(object_path, false)
        }

        pub fn grant_admins_full_control_if_exists(object_path: &str) -> Result<()> {
            grant_impl(object_path, true)
        }

        fn grant_impl(object_path: &str, ignore_missing: bool) -> Result<()> {
            enable_privilege("SeTakeOwnershipPrivilege");
            enable_privilege("SeRestorePrivilege");

            let mut sid = builtin_admins_sid()?;
            let sid_ptr: PsId = sid.as_mut_ptr().cast();
            let path_w = wide_z(object_path);

            // Step 1: Take ownership (only requires SeTakeOwnershipPrivilege, never KEY_WRITE).
            let owner_err = unsafe {
                SetNamedSecurityInfoW(
                    path_w.as_ptr(),
                    SE_REGISTRY_KEY,
                    OWNER_SECURITY_INFORMATION,
                    sid_ptr,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if owner_err == ERROR_FILE_NOT_FOUND && ignore_missing {
                return Ok(());
            }
            if owner_err != ERROR_SUCCESS {
                bail!(
                    "failed to take ownership of {object_path} (Win32 error {owner_err}; run as Administrator)"
                );
            }

            // Step 2: Read existing DACL, add Administrators FullControl, and apply it.
            let mut old_dacl: Pacl = ptr::null_mut();
            let mut sd: *mut c_void = ptr::null_mut();
            let get_err = unsafe {
                GetNamedSecurityInfoW(
                    path_w.as_ptr(),
                    SE_REGISTRY_KEY,
                    DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut old_dacl,
                    ptr::null_mut(),
                    &mut sd,
                )
            };
            if get_err != ERROR_SUCCESS {
                bail!("GetNamedSecurityInfoW failed on {object_path} (Win32 error {get_err})");
            }

            let ea = ExplicitAccessW {
                grf_access_permissions: KEY_ALL_ACCESS,
                grf_access_mode: SET_ACCESS,
                grf_inheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                trustee: TrusteeW {
                    p_multiple_trustee: ptr::null_mut(),
                    multiple_trustee_operation: 0,
                    trustee_form: TRUSTEE_IS_SID,
                    trustee_type: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstr_name: sid_ptr,
                },
            };
            let mut new_dacl: Pacl = ptr::null_mut();
            let acl_err = unsafe { SetEntriesInAclW(1, &ea, old_dacl, &mut new_dacl) };
            if !sd.is_null() {
                unsafe { LocalFree(sd) };
            }
            if acl_err != ERROR_SUCCESS {
                bail!("SetEntriesInAclW failed on {object_path} (Win32 error {acl_err})");
            }

            let dacl_err = unsafe {
                SetNamedSecurityInfoW(
                    path_w.as_ptr(),
                    SE_REGISTRY_KEY,
                    DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    new_dacl,
                    ptr::null_mut(),
                )
            };
            if !new_dacl.is_null() {
                unsafe { LocalFree(new_dacl) };
            }
            if dacl_err != ERROR_SUCCESS {
                bail!(
                    "SetNamedSecurityInfoW(DACL) failed on {object_path} (Win32 error {dacl_err})"
                );
            }
            Ok(())
        }
    }

    fn sign_apo_dll_if_unsigned(dll: &Path) -> Result<()> {
        let escaped = dll.to_string_lossy().replace('\'', "''");
        let script = format!(
            "$ErrorActionPreference = 'Stop'; \
             $dll = '{escaped}'; \
             $sig = Get-AuthenticodeSignature -FilePath $dll; \
             if ($sig.Status -eq 'Valid') {{ Write-Output 'ALREADY_SIGNED'; exit 0 }}; \
             Stop-Service -Name Audiosrv -Force -ErrorAction SilentlyContinue; \
             $subject = 'CN=DeckPad Local APO Signing'; \
             $cert = Get-ChildItem Cert:\\LocalMachine\\My | Where-Object {{ $_.Subject -eq $subject -and $_.HasPrivateKey }} | Select-Object -First 1; \
             if (-not $cert) {{ \
               $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject $subject -KeyUsage DigitalSignature -KeyAlgorithm RSA -KeyLength 2048 -CertStoreLocation 'Cert:\\LocalMachine\\My' -NotAfter (Get-Date).AddYears(10) \
             }}; \
             $pub = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2(,$cert.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Cert)); \
             foreach ($storeName in @('Root', 'TrustedPublisher')) {{ \
               $store = New-Object System.Security.Cryptography.X509Certificates.X509Store($storeName, 'LocalMachine'); \
               $store.Open('ReadWrite'); \
               try {{ \
                 if (-not ($store.Certificates | Where-Object {{ $_.Thumbprint -eq $cert.Thumbprint }})) {{ $store.Add($pub) }} \
               }} finally {{ $store.Close() }} \
             }}; \
             $res = Set-AuthenticodeSignature -FilePath $dll -Certificate $cert -HashAlgorithm SHA256; \
             if ($res.Status -ne 'Valid') {{ throw ('Authenticode signing failed: ' + $res.Status + ' - ' + $res.StatusMessage) }}; \
             Write-Output ('SIGNED_OK ' + $cert.Thumbprint)"
        );
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .context("failed to run Authenticode signing helper")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            bail!(
                "failed to Authenticode-sign APO DLL {}: {} {}",
                dll.display(),
                stdout.trim(),
                stderr.trim()
            );
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        println!("APO DLL Authenticode status: {}", stdout.trim());
        Ok(())
    }

    fn restart_windows_audio() -> Result<()> {
        let status = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Restart-Service -Name Audiosrv -Force",
            ])
            .status()
            .context("failed to restart Windows Audio service")?;
        if !status.success() {
            bail!("Restart-Service Audiosrv exited with {status}");
        }
        Ok(())
    }

    fn status() -> Result<()> {
        let registered = is_apo_registered_on_system();
        println!(
            "DeckPad Windows APO ({DECKPAD_APO_CLSID}): {}",
            if registered { "REGISTERED" } else { "NOT REGISTERED" }
        );
        let reg = WindowsRegistry;
        let endpoints = list_active_capture_endpoints();
        if endpoints.is_empty() {
            println!("No active capture endpoints found.");
            return Ok(());
        }
        for ep in endpoints {
            let attached_efx = read_endpoint_fx_snapshot(&reg, &ep.guid, FxMode::Efx)
                .ok()
                .and_then(|fx| fx.original_apo_clsid)
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(DECKPAD_APO_CLSID));
            let attached_sfx = read_endpoint_fx_snapshot(&reg, &ep.guid, FxMode::Sfx)
                .ok()
                .and_then(|fx| fx.original_apo_clsid)
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(DECKPAD_APO_CLSID));
            let state = if attached_efx {
                "INSTALLED (EFX)"
            } else if attached_sfx {
                "LEGACY SFX (re-run install to migrate to EFX)"
            } else {
                "none"
            };
            println!("  {} | {} | APO={state}", ep.guid, ep.name);
        }
        Ok(())
    }

    fn install(
        dll_override: Option<PathBuf>,
        device_filter: Option<String>,
        no_restart_audio: bool,
    ) -> Result<String> {
        let dll = resolve_apo_dll(dll_override)?;
        // Windows 10/11 audiodg.exe requires APO DLLs to carry a trusted Authenticode signature.
        sign_apo_dll_if_unsigned(&dll)?;
        let dll_str = dll.to_string_lossy().into_owned();
        let spec = ApoRegistrationSpec::new(dll_str.clone());
        let mut reg = WindowsRegistry;
        register_apo(&mut reg, &spec)
            .map_err(|err| anyhow::anyhow!("COM/APO registration failed (run as Administrator): {err}"))?;
        println!("Registered DeckPad APO COM server: {dll_str}");

        let endpoints = list_active_capture_endpoints();
        let filter_lower = device_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let targets: Vec<CaptureEndpoint> = endpoints
            .into_iter()
            .filter(|ep| match &filter_lower {
                Some(f) => {
                    ep.guid.to_ascii_lowercase().contains(f)
                        || ep.name.to_ascii_lowercase().contains(f)
                }
                None => true,
            })
            .collect();

        if targets.is_empty() {
            bail!("No matching active Windows microphone capture endpoints found.");
        }

        for ep in &targets {
            ensure_fx_key_writable(&ep.guid)?;
            // Clean up any legacy SFX (,5) attachment from earlier DeckPad versions:
            // Windows Capture endpoints only load EFX (,7) and MFX (,6), never SFX (,5).
            let legacy_sfx = read_endpoint_fx_snapshot(&reg, &ep.guid, FxMode::Sfx)
                .ok()
                .and_then(|fx| fx.original_apo_clsid)
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(DECKPAD_APO_CLSID));
            if legacy_sfx {
                let _ = restore_endpoint_fx(&mut reg, &spec, &ep.guid, FxMode::Sfx);
                let fx_key = format!(
                    r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture\{}\FxProperties",
                    ep.guid
                );
                let _ = reg.delete_value(&fx_key, FxMode::Sfx.clsid_value_name());
                let _ = reg.delete_value(&fx_key, FxMode::Sfx.processing_modes_value_name());
            }
            install_endpoint_fx(&mut reg, &spec, &ep.guid, FxMode::Efx).map_err(|err| {
                anyhow::anyhow!("failed to attach APO (EFX) to {} ({}): {err}", ep.name, ep.guid)
            })?;
            println!("Attached DeckPad APO (EFX) to {} ({})", ep.name, ep.guid);
        }

        // Allow Windows `audiodg.exe` to load unsigned user-mode APO DLLs.
        reg.set_value(
            WINDOWS_AUDIO_KEY,
            DISABLE_PROTECTED_AUDIO_DG,
            &RegValue::Dword(1),
        )
        .map_err(|err| {
            anyhow::anyhow!("failed to set DisableProtectedAudioDG=1 (run as Administrator): {err}")
        })?;
        println!("Enabled DisableProtectedAudioDG=1 for unsigned APO loading.");

        if !no_restart_audio {
            println!("Restarting Windows Audio service (Audiosrv)...");
            restart_windows_audio()?;
            println!("Windows Audio restarted. DeckPad mic injection is ready.");
        }
        let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
        Ok(format!(
            "Installed DeckPad APO (EFX) on {} endpoint(s): {}",
            targets.len(),
            names.join(", ")
        ))
    }

    fn uninstall(no_restart_audio: bool) -> Result<String> {
        let spec = ApoRegistrationSpec::new("");
        let mut reg = WindowsRegistry;
        for ep in list_active_capture_endpoints() {
            for mode in [FxMode::Efx, FxMode::Sfx] {
                let attached = read_endpoint_fx_snapshot(&reg, &ep.guid, mode)
                    .ok()
                    .and_then(|fx| fx.original_apo_clsid)
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(DECKPAD_APO_CLSID));
                if attached {
                    let _ = ensure_fx_key_writable(&ep.guid);
                    restore_endpoint_fx(&mut reg, &spec, &ep.guid, mode).map_err(|err| {
                        anyhow::anyhow!(
                            "failed to restore {} FxProperties on {}: {err}",
                            mode.as_str(),
                            ep.name
                        )
                    })?;
                    println!(
                        "Restored original audio FX ({}) on {} ({})",
                        mode.as_str(),
                        ep.name,
                        ep.guid
                    );
                }
            }
        }
        unregister_apo(&mut reg, &spec)
            .map_err(|err| anyhow::anyhow!("COM/APO unregistration failed (run as Administrator): {err}"))?;
        println!("Unregistered DeckPad APO COM server.");
        let _ = reg.delete_value(WINDOWS_AUDIO_KEY, DISABLE_PROTECTED_AUDIO_DG);

        if !no_restart_audio {
            println!("Restarting Windows Audio service (Audiosrv)...");
            restart_windows_audio()?;
            println!("Windows Audio restarted.");
        }
        Ok("Uninstalled DeckPad APO and restored original audio FX.".into())
    }

    #[allow(dead_code)]
    fn _assert_path_used(_p: &Path) {}
}
