//! `share` 的參數。只有明列的形式會被接受，其餘在碰到任何資源之前失敗。
use std::path::PathBuf;

pub const USAGE: &str = "用法：
  serialwrap share [COMx] [--profile 名稱] [--baud 數值] [--json] [--keep-log 檔案 | --discard-log]
  serialwrap share stop [--keep-log 檔案 | --discard-log]
  serialwrap share status

不給 COMx 時列出可分享的 COM 供選擇。未指定 --profile 時遠端只能觀看。
按 Ctrl+C 或執行 share stop 會撤銷授權並釋放 COM。";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogChoice {
    Keep(PathBuf),
    Discard,
    /// 使用者沒有指定；有終端就詢問，否則保留待選。
    Ask,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    pub com: Option<String>,
    pub profile: Option<String>,
    pub baud: Option<u32>,
    pub json: bool,
    pub log: LogChoice,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Start(Start),
    Stop(LogChoice),
    Status,
    Help,
}
/// `COM`／`LPT` 後面恰好一個數字才是 Windows 的保留名稱；上標 1～3 也算。
fn numbered_device(stem: &str) -> bool {
    let mut number = ["COM", "LPT"].iter().find_map(|p| stem.strip_prefix(p)).unwrap_or("").chars();
    matches!((number.next(), number.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
}
/// 匯出位置。Windows 會把 `COM7`、`NUL` 這類名稱當成裝置開啟，因此不論在哪個目錄都不接受。
pub fn log_path(raw: &str) -> Result<PathBuf, String> {
    let device = raw.split(['/', '\\']).any(|part| {
        let stem = part.split(['.', ':']).next().unwrap_or("").trim().to_ascii_uppercase();
        numbered_device(&stem) || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
    });
    let slashes = raw.replace('/', r"\");
    if raw.trim().is_empty() || device || slashes.starts_with(r"\\.\") || slashes.starts_with(r"\\?\") {
        return Err("--keep-log 必須是一般檔案路徑".into());
    }
    std::path::absolute(raw).map_err(|_| "--keep-log 必須是一般檔案路徑".into())
}
pub fn parse(args: &[String]) -> Result<Command, String> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(Command::Help);
    }
    let (stop, rest) = match args.first().map(String::as_str) {
        Some("status") if args.len() == 1 => return Ok(Command::Status),
        Some("status") => return Err("share status 不接受其他參數".into()),
        Some("stop") => (true, &args[1..]),
        _ => (false, args),
    };
    let mut start = Start { com: None, profile: None, baud: None, json: false, log: LogChoice::Ask };
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut value = || match inline.clone().or_else(|| rest.next().filter(|v| !v.starts_with("--")).cloned()) {
            Some(value) if !value.is_empty() => Ok(value),
            _ => Err(format!("{name} 需要一個值")),
        };
        match name {
            "--keep-log" if start.log == LogChoice::Ask => start.log = LogChoice::Keep(log_path(&value()?)?),
            "--discard-log" if start.log == LogChoice::Ask && inline.is_none() => start.log = LogChoice::Discard,
            "--profile" if !stop && start.profile.is_none() => start.profile = Some(value()?),
            "--baud" if !stop && start.baud.is_none() => {
                let baud = value()?.parse::<u32>().ok().filter(|b| *b > 0).ok_or("--baud 必須是正整數")?;
                start.baud = Some(baud);
            }
            "--json" if !stop && !start.json && inline.is_none() => start.json = true,
            com if !stop && start.com.is_none() && !com.starts_with('-') => {
                start.com = Some(sw_pal::share_device::canonical_com(com).ok_or("COM 必須是 COM1 這類名稱")?);
            }
            _ => return Err(format!("不支援或重複的參數：{name}")),
        }
    }
    Ok(if stop { Command::Stop(start.log) } else { Command::Start(start) })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn log_path_never_names_a_device() {
        for bad in ["COM5", "com7.log", "logs/COM3", r"C:\logs\NUL", "nul.txt", "AUX", "LPT1:", r"\\.\COM12", r"\\?\C:\x", "//./COM12", "//?/C:/x",
            "COM0", "COM\u{b9}.log", "lpt\u{b3}", " "] {
            assert!(log_path(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn log_path_accepts_ordinary_names_that_only_resemble_a_device() {
        for good in ["COM5-rx.log", "com10board.log", "COM10.log", "comb.log", "lptx.log", "com.log", "comb/out.log", "out.log", "auxiliary.log"] {
            let path = log_path(good).unwrap();
            assert!(path.is_absolute() && path.ends_with(good), "{path:?}");
        }
    }
}
