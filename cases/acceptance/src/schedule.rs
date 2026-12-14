//! Retain Windows' real task builders. Substitute the task store in this process
//! so installing, re-registering and disabling can never touch the user's tasks.
use crate::{lab::*, transition::archive};
use serde_json::{json, Value};
const TASK_STORE: &str = r#"
$ErrorActionPreference='Stop'
Import-Module ScheduledTasks
$identity=[Security.Principal.WindowsIdentity]::GetCurrent()
$data=@{sid=$identity.User.Value;user=$identity.Name;system=[Environment]::SystemDirectory;
  task=$null;registered=[Collections.Generic.List[object]]::new();disables=[Collections.Generic.List[bool]]::new()}
function Get-ScheduledTask { $data.task }
function Register-ScheduledTask {
 param($TaskName,$TaskPath,$Description,$Action,$Trigger,$Principal,$Settings,[switch]$Force)
 if($data.task -and !$Force){throw 'Task already exists'}
 $data.registered.Add(@{name=$TaskName;path=$TaskPath;description=$Description;force=[bool]$Force;
    actions=@($Action|ForEach-Object {@{exe=$_.Execute;arguments=$_.Arguments}})
    triggers=@($Trigger|ForEach-Object {@{class=$_.CimClass.CimClassName;days=$_.DaysInterval;at=$_.StartBoundary;user=$_.UserId}})
    user=$Principal.UserId;logon=[string]$Principal.LogonType;level=[string]$Principal.RunLevel
    multiple=[string]$Settings.MultipleInstances;available=$Settings.StartWhenAvailable;ac=$Settings.DisallowStartIfOnBatteries;
    stop=$Settings.StopIfGoingOnBatteries;limit=$Settings.ExecutionTimeLimit})
 $data.task=[pscustomobject]@{TaskName=$TaskName;TaskPath=$TaskPath;Description=$Description;Actions=@($Action);Principal=$Principal}
}
function Disable-ScheduledTask {param($InputObject) $data.disables.Add([object]::ReferenceEquals($data.task,$InputObject))}
function Capture([string]$operation,[scriptblock]$call){
 $reason=''
 try{& $call|Out-Null}catch{$reason=$_.Exception.Message}
 $data[$operation]=@{count=$data.registered.Count;disabled=$data.disables.Count;reason=$reason}
}
Capture 'installed' { & $env:INSTALLER -Client cli -Archive $env:ZIP_PATH -InstallRoot $env:DEST }
Capture 'again' { & $env:ENTRY -InstallRoot $env:DEST }
Capture 'off' { & $env:ENTRY -InstallRoot $env:DEST -Disable }
$data.task.Description='Foreign task'
Capture 'foreign' { & $env:ENTRY -InstallRoot $env:DEST }
Capture 'foreignOff' { & $env:ENTRY -InstallRoot $env:DEST -Disable }
$data.Remove('task')
$data|ConvertTo-Json -Depth 7 -Compress
"#;
pub fn run() {
    scenario(
        "install, re-register, disable, keep foreign task intact",
        &[587, 588, 589, 590, 591],
        || {
            let l = Lab::new();
            let mut cmd = l.product("pwsh.exe");
            let root = l.dir.join("scheduled update");
            cmd.env("DEST", &root)
                .env("ZIP_PATH", archive())
                .env("INSTALLER", source().join("scripts/install.ps1"))
                .env("ENTRY", source().join("scripts/schedule.ps1"))
                .args(["-NoProfile", "-NonInteractive", "-Command", TASK_STORE]);
            let out = l.launch(&mut cmd, &[]);
            let report: Value = serde_json::from_str(out.ok().stdout.lines().last().unwrap())
                .expect("task store observations");
            for (step, n, off) in [
                ("installed", 1, 0),
                ("again", 2, 0),
                ("off", 2, 1),
                ("foreign", 2, 1),
                ("foreignOff", 2, 1),
            ] {
                let row = &report[step];
                let error = row["reason"].as_str().unwrap();
                if step.starts_with("foreign") {
                    assert!(error.starts_with("Foreign or different task exists"));
                } else {
                    assert!(error.is_empty(), "{step}: {error}");
                }
                assert_eq!(row["count"], n);
                assert_eq!(row["disabled"], off);
            }
            assert_eq!(report["disables"], json!([true]));
            let sid = report["sid"].as_str().unwrap();
            let user = &report["user"];
            let system = report["system"].as_str().unwrap();
            assert!(sid.starts_with("S-1-") && user.is_string());
            let exe = format!(r"{system}\WindowsPowerShell\v1.0\powershell.exe");
            let line = format!(
                r#"-NoProfile -NonInteractive -WindowStyle Hidden -File "{}\update.ps1" -InstallRoot "{}""#,
                root.display(),
                root.display()
            );
            let calls = report["registered"].as_array().unwrap();
            assert_eq!(calls.len(), 2);
            for (i, call) in calls.iter().enumerate() {
                assert!(call["name"] == format!("Zodchi Update {sid}"));
                assert_eq!(call["path"], "\\");
                assert!(call["description"] == format!("Zodchi auto-update for {sid}"));
                assert_eq!(call["force"], i == 1);
                assert_eq!(call["actions"], json!([{"exe":exe,"arguments":line}]));
                let triggers = call["triggers"].as_array().unwrap();
                assert_eq!(triggers.len(), 2);
                let daily = triggers
                    .iter()
                    .find(|r| r["class"] == "MSFT_TaskDailyTrigger")
                    .unwrap();
                let logon = triggers
                    .iter()
                    .find(|r| r["class"] == "MSFT_TaskLogonTrigger")
                    .unwrap();
                assert_eq!(daily["days"], 1);
                assert!(daily["at"].as_str().unwrap().contains("T12:00:00"));
                assert!(&logon["user"] == user && &call["user"] == user);
                assert_eq!(call["level"], "Limited");
                assert_eq!(call["logon"], "Interactive");
                assert_eq!(call["multiple"], "IgnoreNew");
                assert_eq!(call["available"], true);
                assert_eq!(call["ac"], false);
                assert_eq!(call["stop"], false);
                assert_eq!(call["limit"], "PT1H");
            }
        },
    );
}
