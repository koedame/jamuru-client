use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
const CODE_LENGTH: usize = 8;
const CODE_FILE: &str = "web_code";
const WAIT_AFTER_A_WRONG_CODE: Duration = Duration::from_secs(1);
const MAX_CONNECTIONS: usize = 64;
const MAX_CONNECTIONS_FROM_ONE_ADDRESS: usize = 8;

#[derive(Default)]
pub struct Connections {
    open: Mutex<HashMap<IpAddr, usize>>,
}

pub struct Connection {
    among: Arc<Connections>,
    from: IpAddr,
}

impl Connections {
    pub fn open(self: &Arc<Self>, from: IpAddr, has_the_code: bool) -> Option<Connection> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if !has_the_code && open.values().sum::<usize>() >= MAX_CONNECTIONS {
            return None;
        }
        let from_there = open.entry(from).or_default();
        if *from_there >= MAX_CONNECTIONS_FROM_ONE_ADDRESS {
            return None;
        }
        *from_there += 1;
        Some(Connection {
            among: self.clone(),
            from,
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let mut open = self.among.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(from_there) = open.get_mut(&self.from) {
            *from_there -= 1;
            if *from_there == 0 {
                open.remove(&self.from);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Admitted,
    Denied,
    TooSoon,
}

pub struct Access {
    code: String,
    refused: Mutex<HashMap<IpAddr, Instant>>,
    admitted: Mutex<HashSet<IpAddr>>,
}

impl Access {
    pub fn load() -> Result<Self> {
        let directory =
            jamjam::config::config_dir().context("cannot tell where the settings directory is")?;
        Ok(Self::with_code(code_in(&directory)?))
    }

    fn with_code(code: String) -> Self {
        Self {
            code,
            refused: Mutex::new(HashMap::new()),
            admitted: Mutex::new(HashSet::new()),
        }
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn has_admitted(&self, from: IpAddr) -> bool {
        let admitted = self.admitted.lock().unwrap_or_else(|e| e.into_inner());
        admitted.contains(&from)
    }

    pub fn admit(&self, from: IpAddr, offered: Option<&str>) -> Admission {
        self.admit_at(from, offered, Instant::now())
    }

    fn admit_at(&self, from: IpAddr, offered: Option<&str>, now: Instant) -> Admission {
        let Some(offered) = offered else {
            return Admission::Denied;
        };
        let mut refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
        refused.retain(|_, at| now.duration_since(*at) < WAIT_AFTER_A_WRONG_CODE);
        if refused.contains_key(&from) {
            return Admission::TooSoon;
        }
        if normalized(offered) == self.code {
            let mut admitted = self.admitted.lock().unwrap_or_else(|e| e.into_inner());
            admitted.insert(from);
            return Admission::Admitted;
        }
        refused.insert(from, now);
        Admission::Denied
    }
}

pub fn grouped(code: &str) -> String {
    let (head, tail) = code.split_at(code.len() / 2);
    format!("{head}-{tail}")
}

fn normalized(offered: &str) -> String {
    offered
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn is_a_code(text: &str) -> bool {
    text.len() == CODE_LENGTH && text.bytes().all(|byte| ALPHABET.contains(&byte))
}

fn code_in(directory: &Path) -> Result<String> {
    let path = directory.join(CODE_FILE);
    if let Ok(saved) = std::fs::read_to_string(&path) {
        let saved = saved.trim();
        if is_a_code(saved) {
            return Ok(saved.to_string());
        }
    }

    let code: String = (0..CODE_LENGTH)
        .map(|_| ALPHABET[rand::random_range(0..ALPHABET.len())] as char)
        .collect();
    std::fs::create_dir_all(directory)
        .with_context(|| format!("cannot make {}", directory.display()))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&path)
        .and_then(|mut file| {
            #[cfg(unix)]
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            writeln!(file, "{code}")
        })
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "ABCD2345";

    fn phone() -> IpAddr {
        IpAddr::from([192, 168, 1, 20])
    }

    #[test]
    fn 一台が接続を使い切ろうとしてもほかの端末は接続できること() {
        let connections = Arc::new(Connections::default());
        let greedy = IpAddr::from([192, 168, 1, 99]);

        let held: Vec<_> = (0..MAX_CONNECTIONS)
            .filter_map(|_| connections.open(greedy, false))
            .collect();

        assert_eq!(held.len(), MAX_CONNECTIONS_FROM_ONE_ADDRESS);
        assert!(connections.open(phone(), false).is_some());
    }

    #[test]
    fn 接続が全部埋まっているときは断り終わった分はまた受けること() {
        let connections = Arc::new(Connections::default());
        let mut held: Vec<_> = (0..MAX_CONNECTIONS)
            .filter_map(|n| connections.open(IpAddr::from([10, 0, 0, n as u8]), false))
            .collect();

        let refused = connections.open(phone(), false).is_none();
        held.pop();

        assert!(refused);
        assert!(connections.open(phone(), false).is_some());
    }

    #[test]
    fn コードを知らない端末が接続を埋めてもコードを通した端末は接続できること() {
        let access = Access::with_code(CODE.to_string());
        access.admit(phone(), Some(CODE));
        let connections = Arc::new(Connections::default());
        let _held: Vec<_> = (0..MAX_CONNECTIONS)
            .filter_map(|n| connections.open(IpAddr::from([10, 0, 0, n as u8]), false))
            .collect();

        assert!(connections
            .open(phone(), access.has_admitted(phone()))
            .is_some());
    }

    #[test]
    fn コードを間違えた端末はコードを通した端末として扱わないこと() {
        let access = Access::with_code(CODE.to_string());

        access.admit(phone(), Some("ZZZZ9999"));

        assert!(!access.has_admitted(phone()));
    }

    #[test]
    fn 区切りと小文字で打った接続コードを受け付けること() {
        let access = Access::with_code(CODE.to_string());

        assert_eq!(
            access.admit(phone(), Some("abcd-2345")),
            Admission::Admitted
        );
    }

    #[test]
    fn 違う接続コードを打った直後は正しいコードでも待たせること() {
        let access = Access::with_code(CODE.to_string());
        let start = Instant::now();

        assert_eq!(
            access.admit_at(phone(), Some("ZZZZ9999"), start),
            Admission::Denied
        );
        assert_eq!(
            access.admit_at(phone(), Some(CODE), start),
            Admission::TooSoon
        );
        assert_eq!(
            access.admit_at(phone(), Some(CODE), start + WAIT_AFTER_A_WRONG_CODE),
            Admission::Admitted
        );
    }

    #[test]
    fn 違う接続コードを打った端末があってもほかの端末を待たせないこと() {
        let access = Access::with_code(CODE.to_string());
        let start = Instant::now();

        access.admit_at(IpAddr::from([192, 168, 1, 99]), Some("ZZZZ9999"), start);

        assert_eq!(
            access.admit_at(phone(), Some(CODE), start),
            Admission::Admitted
        );
    }

    #[test]
    fn 接続コードは一度作ったら次の起動でも同じであること() {
        let directory = tempfile::tempdir().unwrap();

        let first = code_in(directory.path()).unwrap();
        let second = code_in(directory.path()).unwrap();

        assert!(is_a_code(&first));
        assert_eq!(first, second);
    }

    #[cfg(unix)]
    #[test]
    fn 接続コードのファイルは持ち主だけが読めること() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();

        code_in(directory.path()).unwrap();

        let mode = std::fs::metadata(directory.path().join(CODE_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn 壊れた接続コードのファイルを作り直すときも持ち主だけが読めること() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CODE_FILE);
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        code_in(directory.path()).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
