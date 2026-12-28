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
        ApoRegistrationSpec, FxMode, WindowsRegistry, install_endpoint_fx,
        is_apo_registered_on_system, read_endpoint_fx_snapshot, register_apo, restore_endpoint_fx,
        unregister_apo,
    };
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
    /// (which Windows normally assigns to `TrustedInstaller`).
    fn ensure_fx_key_writable(guid: &str) -> Result<()> {
        let clean_guid: String = guid
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '{' | '}' | '-'))
            .collect();
        let script = format!(
            r#"
$ErrorActionPreference = 'Stop'
$subkey = 'SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture\{clean_guid}\FxProperties'
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public class PrivHelper {{
    [DllImport("advapi32.dll", ExactSpelling=true, SetLastError=true)]
    static extern bool AdjustTokenPrivileges(IntPtr htok, bool disall, ref TokPriv1Luid newst, int len, IntPtr prev, IntPtr relen);
    [DllImport("advapi32.dll", ExactSpelling=true, SetLastError=true)]
    static extern bool OpenProcessToken(IntPtr h, int acc, ref IntPtr phtok);
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool LookupPrivilegeValue(string host, string name, ref long pluid);
    [StructLayout(LayoutKind.Sequential, Pack=1)]
    struct TokPriv1Luid {{ public int Count; public long Luid; public int Attr; }}
    public static void Enable(string priv) {{
        IntPtr htok = IntPtr.Zero;
        OpenProcessToken(System.Diagnostics.Process.GetCurrentProcess().Handle, 0x28, ref htok);
        TokPriv1Luid tp; tp.Count = 1; tp.Luid = 0; tp.Attr = 2;
        LookupPrivilegeValue(null, priv, ref tp.Luid);
        AdjustTokenPrivileges(htok, false, ref tp, 0, IntPtr.Zero, IntPtr.Zero);
    }}
}}
"@
[PrivHelper]::Enable('SeTakeOwnershipPrivilege')
[PrivHelper]::Enable('SeRestorePrivilege')
$admin = New-Object System.Security.Principal.SecurityIdentifier('S-1-5-32-544')
$key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($subkey, [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree, [System.Security.AccessControl.RegistryRights]::TakeOwnership)
if ($null -eq $key) {{
    $parent = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture\{clean_guid}', $true)
    if ($parent) {{ $parent.CreateSubKey('FxProperties') | Out-Null; $parent.Close() }}
    exit 0
}}
$acl = $key.GetAccessControl()
$acl.SetOwner($admin)
$key.SetAccessControl($acl)
$key.Close()

$key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($subkey, [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree, [System.Security.AccessControl.RegistryRights]::ChangePermissions)
$acl = $key.GetAccessControl()
$rule = New-Object System.Security.AccessControl.RegistryAccessRule($admin, [System.Security.AccessControl.RegistryRights]::FullControl, [System.Security.AccessControl.InheritanceFlags]::ContainerInherit, [System.Security.AccessControl.PropagationFlags]::None, [System.Security.AccessControl.AccessControlType]::Allow)
$acl.SetAccessRule($rule)
$key.SetAccessControl($acl)
$key.Close()
"#
        );
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .status()
            .context("failed to run PowerShell ACL helper for FxProperties")?;
        if !status.success() {
            bail!("failed to take ownership of FxProperties for {clean_guid} (run as Administrator)");
        }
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
            let attached = read_endpoint_fx_snapshot(&reg, &ep.guid, FxMode::Sfx)
                .ok()
                .and_then(|fx| fx.original_apo_clsid)
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(DECKPAD_APO_CLSID));
            println!(
                "  {} | {} | APO={}",
                ep.guid,
                ep.name,
                if attached { "INSTALLED" } else { "none" }
            );
        }
        Ok(())
    }

    fn install(
        dll_override: Option<PathBuf>,
        device_filter: Option<String>,
        no_restart_audio: bool,
    ) -> Result<String> {
        let dll = resolve_apo_dll(dll_override)?;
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
            install_endpoint_fx(&mut reg, &spec, &ep.guid, FxMode::Sfx).map_err(|err| {
                anyhow::anyhow!("failed to attach APO to {} ({}): {err}", ep.name, ep.guid)
            })?;
            println!("Attached DeckPad APO to {} ({})", ep.name, ep.guid);
        }

        if !no_restart_audio {
            println!("Restarting Windows Audio service (Audiosrv)...");
            restart_windows_audio()?;
            println!("Windows Audio restarted. DeckPad mic injection is ready.");
        }
        let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
        Ok(format!(
            "Installed DeckPad APO on {} endpoint(s): {}",
            targets.len(),
            names.join(", ")
        ))
    }

    fn uninstall(no_restart_audio: bool) -> Result<String> {
        let spec = ApoRegistrationSpec::new("");
        let mut reg = WindowsRegistry;
        for ep in list_active_capture_endpoints() {
            let attached = read_endpoint_fx_snapshot(&reg, &ep.guid, FxMode::Sfx)
                .ok()
                .and_then(|fx| fx.original_apo_clsid)
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(DECKPAD_APO_CLSID));
            if attached {
                let _ = ensure_fx_key_writable(&ep.guid);
                restore_endpoint_fx(&mut reg, &spec, &ep.guid, FxMode::Sfx).map_err(|err| {
                    anyhow::anyhow!("failed to restore FxProperties on {}: {err}", ep.name)
                })?;
                println!("Restored original audio FX on {} ({})", ep.name, ep.guid);
            }
        }
        unregister_apo(&mut reg, &spec)
            .map_err(|err| anyhow::anyhow!("COM/APO unregistration failed (run as Administrator): {err}"))?;
        println!("Unregistered DeckPad APO COM server.");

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
