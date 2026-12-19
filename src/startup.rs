use crate::{
    registry::{read, write},
    session,
};
use std::{io, path::PathBuf};
use windows::{
    Win32::System::{Com::*, TaskScheduler::*, Variant::VARIANT},
    core::BSTR,
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use winreg::{
    enums::{REG_BINARY, REG_SZ},
    types::{FromRegValue, ToRegValue},
};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVAL: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "MacStyleIME";

pub struct Apartment;
impl Apartment {
    pub fn init() -> io::Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(io::Error::other)?
        };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn xml(sid: &str, exe: &str, dir: &str) -> String {
    let exe = escape(exe);
    let dir = escape(dir);
    format!(
        r#"<Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
    <Triggers/>
    <Principals><Principal id="Author"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
    <Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand><StartWhenAvailable>true</StartWhenAvailable><ExecutionTimeLimit>PT0S</ExecutionTimeLimit></Settings>
    <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>--autostart-task</Arguments><WorkingDirectory>{dir}</WorkingDirectory></Exec></Actions>
    </Task>"#
    )
}
fn same_account(a: &str, b: &str) -> bool {
    // Account names can contain non-ASCII letters. Use Windows' ordinal case rules.
    let a = crate::wide(a);
    let b = crate::wide(b);
    unsafe { CompareStringOrdinal(a.as_ptr(), -1, b.as_ptr(), -1, 1) == CSTR_EQUAL }
}

fn matches_task(actual: &str, expected: &str, sam: Option<&str>) -> io::Result<bool> {
    use roxmltree::{Document, Node};
    fn matches(a: Node, b: Node, sam: Option<&str>) -> bool {
        let name = b.tag_name().name();
        if a.tag_name() != b.tag_name()
            || !b
                .attributes()
                .all(|attr| a.attribute(attr.name()) == Some(attr.value()))
        {
            return false;
        }
        let count = |n: Node| n.children().filter(Node::is_element).count();
        if name != "Task" && name != "Settings" && count(a) != count(b) {
            return false;
        }
        if count(b) == 0 {
            let value = a.text().unwrap_or("").trim();
            let expected = b.text().unwrap_or("").trim();
            if name == "UserId" {
                return value.eq_ignore_ascii_case(expected)
                    || sam.is_some_and(|account| same_account(value, account));
            }
            return value == expected;
        }
        if name == "Settings"
            && a.children()
                .any(|n| n.has_tag_name("Enabled") && n.text() == Some("false"))
        {
            return false;
        }
        b.children().filter(Node::is_element).all(|wanted| {
            let mut found = a
                .children()
                .filter(|n| n.is_element() && n.tag_name() == wanted.tag_name());
            match found.next() {
                Some(child) => found.next().is_none() && matches(child, wanted, sam),
                None => matches!(wanted.tag_name().name(), "Triggers" | "AllowStartOnDemand"),
            }
        })
    }
    let a = Document::parse(actual).map_err(io::Error::other)?;
    let b = Document::parse(expected).map_err(io::Error::other)?;
    Ok(matches(a.root_element(), b.root_element(), sam))
}

pub fn disabled() -> io::Result<bool> {
    Ok(read(APPROVAL, NAME)?
        .is_some_and(|v| v.vtype == REG_BINARY && v.bytes.first().is_some_and(|b| b & 1 != 0)))
}
pub fn reset() -> io::Result<()> {
    write(APPROVAL, NAME, None)
}

pub struct Startup {
    folder: ITaskFolder,
    name: BSTR,
    expected: String,
    command: String,
}
impl Startup {
    pub fn connect() -> io::Result<Self> {
        Self::at(std::env::current_exe()?)
    }
    fn at(path: PathBuf) -> io::Result<Self> {
        let sid = session::sid()?;
        let dir = path
            .parent()
            .and_then(|p| p.to_str())
            .ok_or_else(|| io::Error::other("程序目录无效"))?;
        let exe = path
            .to_str()
            .ok_or_else(|| io::Error::other("程序路径无效"))?;
        let empty = VARIANT::default();
        let folder = unsafe {
            let svc: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)
                .map_err(io::Error::other)?;
            svc.Connect(&empty, &empty, &empty, &empty)
                .map_err(io::Error::other)?;
            svc.GetFolder(&BSTR::from("\\")).map_err(io::Error::other)?
        };
        Ok(Self {
            folder,
            name: BSTR::from(format!("{NAME}-Autostart-{sid}").as_str()),
            expected: xml(&sid, exe, dir),
            command: format!("\"{exe}\" --autostart"),
        })
    }
    fn task(&self) -> io::Result<Option<IRegisteredTask>> {
        match unsafe { self.folder.GetTask(&self.name) } {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.code().0 as u32 == 0x80070002 => Ok(None),
            Err(e) => Err(io::Error::other(e)),
        }
    }
    pub fn start_task(&self) -> io::Result<()> {
        let task = self
            .task()?
            .ok_or_else(|| io::Error::other("未找到管理员启动任务"))?;
        if !self.matches(&task)? {
            return Err(io::Error::other("启动任务与当前程序不匹配"));
        }
        unsafe { task.Run(&VARIANT::default()).map_err(io::Error::other)? };
        Ok(())
    }
    fn matches(&self, t: &IRegisteredTask) -> io::Result<bool> {
        let actual = unsafe { t.Xml().map_err(io::Error::other)? }.to_string();
        matches_task(&actual, &self.expected, session::sam_name().as_deref())
    }
    pub fn registered(&self) -> io::Result<bool> {
        Ok(read(RUN, NAME)?.is_some() || self.task()?.is_some())
    }
    fn configured(&self, enabled: bool, admin: bool) -> io::Result<bool> {
        let run = read(RUN, NAME)?;
        let task = self.task()?;
        if !enabled {
            return Ok(run.is_none() && task.is_none());
        }
        let Some(run) = run else { return Ok(false) };
        if run.vtype != REG_SZ {
            return Ok(false);
        }
        let text = String::from_reg_value(&run)?;
        if text != self.command
            && (text.matches(' ').count() > 1 || text != self.command.replace('"', ""))
        {
            return Ok(false);
        }
        match (admin, task) {
            (true, Some(t)) => self.matches(&t),
            (false, None) => Ok(true),
            _ => Ok(false),
        }
    }
    pub fn needs_elevation(&self, enabled: bool, admin: bool) -> io::Result<bool> {
        Ok(!session::admin()
            && !self.configured(enabled, admin)?
            && ((enabled && admin) || self.task()?.is_some()))
    }
    /// Return whether the registration changed. StartupApproved is owned by the caller.
    pub fn apply(&self, enabled: bool, admin: bool) -> io::Result<bool> {
        let changed = !self.configured(enabled, admin)?;
        if changed {
            let task = self.task()?;
            if !session::admin() && ((enabled && admin) || task.is_some()) {
                return Err(io::Error::other("更新计划任务需要管理员权限"));
            }
            if enabled && admin {
                let empty = VARIANT::default();
                unsafe {
                    self.folder
                        .RegisterTask(
                            &self.name,
                            &BSTR::from(self.expected.as_str()),
                            TASK_CREATE_OR_UPDATE.0,
                            &empty,
                            &empty,
                            TASK_LOGON_INTERACTIVE_TOKEN,
                            &empty,
                        )
                        .map_err(io::Error::other)?
                };
            }
            if enabled {
                write(RUN, NAME, Some(&self.command.to_reg_value()))?;
            }
            if !(enabled && admin) && task.is_some() {
                unsafe {
                    self.folder
                        .DeleteTask(&self.name, 0)
                        .map_err(io::Error::other)?
                };
            }
            if !enabled {
                write(RUN, NAME, None)?;
            }
            if !self.configured(enabled, admin)? {
                return Err(io::Error::other("自启设置回读不一致"));
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn task_user_accepts_only_current_sid_or_qualified_sam_name() {
        let expected = xml("S-1-5-21-42", r"D:\app.exe", r"D:\");
        let account = r"DOMÄIN\开发User";
        let sam = Some(account);
        for (id, allowed) in [
            ("s-1-5-21-42", true),
            (r"DOMÄIN\开发User", true),
            (r"domäin\开发user", true),
            ("S-1-5-21-43", false),
            (r"other\开发User", false),
            ("开发User", false),
            (r"DOMÄIN\other", false),
            ("", false),
        ] {
            let actual = expected.replace("S-1-5-21-42", id);
            assert_eq!(
                matches_task(&actual, &expected, sam).unwrap(),
                allowed,
                "{id}"
            );
        }
        let legacy = expected.replace("S-1-5-21-42", account);
        assert!(!matches_task(&legacy, &expected, None).unwrap());
        assert!(matches_task(&expected, &expected, None).unwrap());
        assert!(!matches_task(&legacy.replace("app.exe", "other.exe"), &expected, sam).unwrap());
    }

    #[test]
    fn scheduler_defaults_and_paths() {
        let x = xml("S-1-2", r"D:\a & b\中.exe", r"D:\a & b");
        let minimal = x
            .replace("<Triggers/>", "")
            .replace("<AllowStartOnDemand>true</AllowStartOnDemand>", "");
        assert!(matches_task(&minimal, &x, None).unwrap());
        for (a, b) in [
            ("S-1-2", "S-1-3"),
            ("中.exe", "wrong.exe"),
            ("HighestAvailable", "LeastPrivilege"),
            ("--autostart-task", "--other"),
            ("<Triggers/>", "<Triggers><LogonTrigger/></Triggers>"),
            ("</Settings>", "<Enabled>false</Enabled></Settings>"),
            ("</Actions>", "<Exec/></Actions>"),
            ("OnDemand>true", "OnDemand>false"),
        ] {
            assert!(!matches_task(&x.replace(a, b), &x, None).unwrap(), "{a}");
        }
        assert!(matches_task("broken", &x, None).is_err());
    }
    #[test]
    #[ignore = "requires a known existing elevated installation, read only"]
    fn verify_existing_installation() {
        let _apt = Apartment::init().unwrap();
        let exe = std::env::var_os("LANGTAP_EXISTING_EXE")
            .or_else(|| std::env::var_os("MACSTYLE_EXISTING_EXE"))
            .unwrap();
        let st = Startup::at(exe.into()).unwrap();
        assert!(st.configured(true, true).unwrap());
    }
    #[test]
    #[ignore = "queries the live Task Scheduler and HKCU, read only"]
    fn scheduler_read_only() {
        let _apt = Apartment::init().unwrap();
        let s = Startup::connect().unwrap();
        s.registered().unwrap();
        if let Some(t) = s.task().unwrap() {
            s.matches(&t).unwrap();
        }
        disabled().unwrap();
    }
}
