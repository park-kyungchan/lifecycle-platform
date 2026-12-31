//! The table of programs that stay (`/root/workspace/platforms/lifecycle-platform/host/programs.json`, a list of rows): which program a directory
//! belongs to (`specs/ap/status.md` R63, `specs/ap/request.md` R37, `specs/ap/intent.md` R33). It is only read here.
use crate::host::System;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub name: String,
    /// Its home: the one directory whose words are filed under its intent.
    pub directory: String,
    /// Further homes: they show the program's brief, and nothing typed there is filed by itself.
    pub also: Vec<String>,
    pub intent: String,
    pub repositories: Vec<String>,
    /// Whose data it holds: `pupils`, `owner` or `none`.
    pub data: String,
}
pub enum Table {
    Absent,
    /// It is there and cannot be used: no row of it counts.
    Broken,
    Rows(Vec<Program>),
}
/// Whether `dir` is `home` or lies below it, both absolute; a path with a `.` or `..` lies nowhere.
pub fn within(dir: &str, home: &str) -> bool {
    let plain = |p: &str| p.starts_with('/') && !p.split('/').any(|c| c == "." || c == "..");
    let home_ = home.trim_end_matches('/');
    plain(dir)
        && plain(home)
        && !home_.is_empty()
        && dir
            .strip_prefix(home_)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}
impl Program {
    fn of_row(row: &Value) -> Option<Self> {
        let word = |k: &str| row[k].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
        let list = |k: &str| -> Option<Vec<String>> {
            let items = row[k].as_array()?.iter();
            items.map(|v| v.as_str().map(str::to_owned)).collect()
        };
        let p = Self {
            name: word("name")?,
            directory: word("directory")?,
            also: list("also")?,
            intent: word("intent")?,
            repositories: list("repositories")?,
            data: word("data")?,
        };
        let whole = p.homes().all(|h| within(h, h));
        whole.then_some(p)
    }
    pub fn homes(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.directory.as_str()).chain(self.also.iter().map(String::as_str))
    }
}
/// The table as the port names it.
pub fn read(s: &impl System) -> Table {
    let Some(path) = s.programs_file() else {
        return Table::Absent;
    };
    let bytes = match s.read(&path.to_string_lossy()) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Table::Absent,
        Err(_) => return Table::Broken,
    };
    let rows = serde_json::from_slice::<Value>(&bytes).ok();
    let rows: Option<Vec<Program>> = rows
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|rows| rows.iter().map(Program::of_row).collect());
    rows.filter(|r| !r.is_empty())
        .map_or(Table::Broken, Table::Rows)
}
/// The program that has `dir` in one of its homes, the deepest home first.
pub fn of<'a>(rows: &'a [Program], dir: &str) -> Option<&'a Program> {
    rows.iter()
        .flat_map(|p| p.homes().map(move |h| (h.len(), p, h)))
        .filter(|(_, _, h)| within(dir, h))
        .max_by_key(|(len, _, _)| *len)
        .map(|(_, p, _)| p)
}
/// The one program whose own home (`directory`, not `also`) holds every one of `dirs`; none without a directory.
pub fn at_home<'a>(rows: &'a [Program], dirs: &[String]) -> Option<&'a Program> {
    let p = of(rows, dirs.first()?)?;
    dirs.iter()
        .all(|d| within(d, &p.directory) && of(rows, d) == Some(p))
        .then_some(p)
}
