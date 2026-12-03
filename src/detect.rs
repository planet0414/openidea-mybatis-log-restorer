//! 自动找日志文件。
//!
//! 三路来源，按可信度排：
//! 1. **配置**：logback.xml 的 `<file>`、log4j2 的 `fileName`、
//!    application.yml/properties 的 `logging.file.name` / `logging.file.path`；
//! 2. **约定**：`logs/app.log`、`target/logs/app.log` 这类常见落点；
//! 3. **扫描**：`**/*.log`（会跳过 gitignore 里的文件，只作兜底）。
//!
//! 平台只给了 `project.stat` / `find_files`，没有列目录的能力
//! （`fs.read_dir` 只认 `fs.read:*` 授权，项目内路径一律 denied），
//! 所以第 2 路只能按名字逐个探，不能扫目录。

use openidea_plugin::{FileKind, Invocation, Project};

/// 超过这个大小就不读尾部判断有没有 SQL，免得撞上宿主 16 MiB 的读文件上限。
const MAX_PROBE: u64 = 12 * 1024 * 1024;
/// 判断「有没有 MyBatis 日志」时只看最后一小段。
const TAIL: usize = 32 * 1024;

/// 常见落点。相对项目根，也可能是相对模块根。
const CONVENTIONAL: &[&str] = &[
    "logs/app.log",
    "logs/spring.log",
    "logs/sql.log",
    "logs/mybatis.log",
    "logs/application.log",
    "logs/info.log",
    "logs/error.log",
    "log/app.log",
    "logs/app.txt",
    "app.log",
    "target/logs/app.log",
    "target/app.log",
    "build/logs/app.log",
    "out/logs/app.log",
];

#[derive(Clone)]
pub struct Candidate {
    /// 展示给用户的路径：项目内就相对，否则绝对。
    pub path: String,
    /// 读取时用的路径（相对项目根或绝对，宿主两种都认）。
    pub read_as: String,
    pub size: u64,
    /// Unix 秒；0 表示文件系统没给。
    pub modified: u64,
    pub has_sql: bool,
    /// 来源：配置 / 约定 / 扫描。
    pub origin: &'static str,
}

pub struct Check {
    pub label: String,
    pub ok: bool,
}

pub struct Report {
    pub candidates: Vec<Candidate>,
    pub checks: Vec<Check>,
    /// 没有打开的项目时，前两项无从谈起。
    pub has_project: bool,
}

impl Report {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "candidates": self.candidates.iter().map(|c| serde_json::json!({
                "path": c.path,
                "readAs": c.read_as,
                "size": c.size,
                "modified": c.modified,
                "hasSql": c.has_sql,
                "origin": c.origin,
            })).collect::<Vec<_>>(),
            "checks": self.checks.iter().map(|c| serde_json::json!({
                "label": c.label,
                "ok": c.ok,
            })).collect::<Vec<_>>(),
            "hasProject": self.has_project,
        })
    }
}

pub fn probe(ctx: &Invocation) -> Report {
    let Some(project) = ctx.project() else {
        return Report {
            candidates: Vec::new(),
            checks: vec![Check { label: "没有打开的项目，无法自动查找".into(), ok: false }],
            has_project: false,
        };
    };

    let root = project.root().unwrap_or_default();
    let mut found: Vec<Candidate> = Vec::new();

    // 1) 配置推导
    let configured = configured_paths(&project);
    let mut checks = vec![Check {
        label: if configured.is_empty() {
            "logback / application 里没有指定日志文件".into()
        } else {
            format!("配置里指到了 {} 个日志路径", configured.len())
        },
        ok: !configured.is_empty(),
    }];
    for (rel, base) in &configured {
        push(&project, &root, rel, base.as_deref(), "配置", &mut found);
    }

    // 2) 约定路径
    let before = found.len();
    for rel in CONVENTIONAL {
        push(&project, &root, rel, None, "约定", &mut found);
    }
    let by_convention = found.len() > before;
    checks.push(Check {
        label: if by_convention {
            "常见路径下找到了日志文件".into()
        } else {
            "logs/、target/logs/ 下没有日志文件".into()
        },
        ok: by_convention,
    });

    // 3) 扫描
    let before = found.len();
    if let Ok(list) = project.find_files("**/*.log", 40) {
        for path in list {
            let rel = relative(&root, &path);
            push(&project, &root, &rel, None, "扫描", &mut found);
        }
    }
    let by_scan = found.len() > before;
    checks.push(Check {
        label: if by_scan {
            "项目里扫到了 .log 文件".into()
        } else {
            "项目里没有 .log 文件（被 gitignore 的扫不到）".into()
        },
        ok: by_scan,
    });

    dedup(&mut found);
    // 有 SQL 的排前面，其次按写入时间新到旧。
    found.sort_by(|a, b| {
        b.has_sql
            .cmp(&a.has_sql)
            .then(b.modified.cmp(&a.modified))
            .then(a.path.cmp(&b.path))
    });

    Report { candidates: found, checks, has_project: true }
}

/// 探一个候选路径：绝对路径直接用，相对路径先按项目根、再按所在模块根试。
fn push(
    project: &Project,
    root: &str,
    rel: &str,
    base: Option<&str>,
    origin: &'static str,
    out: &mut Vec<Candidate>,
) {
    let rel = rel.trim().trim_matches(['"', '\'', '`']);
    if rel.is_empty() {
        return;
    }

    let mut tries: Vec<String> = Vec::new();
    if is_absolute(rel) {
        tries.push(rel.to_string());
    } else {
        tries.push(rel.to_string());
        if let Some(base) = base {
            let joined = format!("{}/{}", base.trim_end_matches(['/', '\\']), rel.trim_start_matches("./"));
            if joined != rel {
                tries.push(joined);
            }
        }
    }

    for read_as in tries {
        let Ok(stat) = project.stat(&read_as) else { continue };
        if stat.kind != FileKind::File || stat.size == 0 {
            continue;
        }
        let path = if is_absolute(&read_as) { display_absolute(root, &read_as) } else { read_as.clone() };
        out.push(Candidate {
            path,
            has_sql: tail_has_sql(project, &read_as, stat.size),
            read_as,
            size: stat.size,
            modified: stat.modified.unwrap_or(0),
            origin,
        });
        return;
    }
}

/// 同样的文件从三路都可能被找到，按读取路径去重（先出现的保留来源）。
fn dedup(list: &mut Vec<Candidate>) {
    let mut seen = std::collections::HashSet::new();
    list.retain(|c| seen.insert(c.read_as.clone()));
}

fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || path.contains(":\\") || path.starts_with("~/")
}

/// `E:\proj\logs\app.log` → `logs\app.log`；不在项目内就原样返回。
fn display_absolute(root: &str, path: &str) -> String {
    if root.is_empty() {
        return path.to_string();
    }
    let r = root.trim_end_matches(['/', '\\']);
    for sep in ['/', '\\'] {
        let with = format!("{r}{sep}");
        if let Some(rest) = path.strip_prefix(&with) {
            return rest.replace('\\', "/");
        }
        let with = format!("{}{sep}", r.replace('\\', "/"));
        if let Some(rest) = path.replace('\\', "/").strip_prefix(&with).map(str::to_string) {
            return rest;
        }
    }
    path.to_string()
}

/// 读文件尾部，看有没有 MyBatis 的 `Preparing:` 行。
fn tail_has_sql(project: &Project, path: &str, size: u64) -> bool {
    if size == 0 || size > MAX_PROBE {
        return false;
    }
    let Ok(text) = project.read_file(path) else { return false };
    let mut start = text.len().saturating_sub(TAIL);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    let tail = &text[start..];
    tail.contains("Preparing:") || tail.contains("==>  Preparing:")
}

fn relative(root: &str, path: &str) -> String {
    display_absolute(root, path)
}

// ---------------------------------------------------------------- 配置解析

/// 从 logback / log4j2 / application 里抠出日志路径，附带「按哪个模块根解析」。
fn configured_paths(project: &Project) -> Vec<(String, Option<String>)> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();

    for glob in ["**/logback*.xml", "**/logback*.groovy", "**/log4j2*.xml"] {
        let Ok(files) = project.find_files(glob, 12) else { continue };
        for file in files {
            let Ok(text) = project.read_file(&file) else { continue };
            let base = module_root(project, &file);
            for path in xml_paths(&text) {
                out.push((path, base.clone()));
            }
        }
    }

    for glob in ["**/application*.yml", "**/application*.yaml", "**/application*.properties"] {
        let Ok(files) = project.find_files(glob, 12) else { continue };
        for file in files {
            let Ok(text) = project.read_file(&file) else { continue };
            if let Some(path) = config_log_path(&text) {
                out.push((path, module_root(project, &file)));
            }
        }
    }

    out
}

/// 配置文件所在的模块根（含 pom.xml / build.gradle 的目录），用于解析相对路径。
fn module_root(project: &Project, file: &str) -> Option<String> {
    let mut dir = file;
    for _ in 0..8 {
        let cut = dir.rfind('/')?;
        dir = &dir[..cut];
        if dir.is_empty() {
            return None;
        }
        if project.stat(&format!("{dir}/pom.xml")).is_ok()
            || project.stat(&format!("{dir}/build.gradle")).is_ok()
            || project.stat(&format!("{dir}/build.gradle.kts")).is_ok()
        {
            return Some(dir.to_string());
        }
    }
    None
}

/// `<file>…</file>` 与 log4j2 的 `fileName="…"`。
fn xml_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for body in between(text, "<file>", "</file>") {
        if let Some(path) = expand(body) {
            out.push(path);
        }
    }
    for attr in ["fileName=\"", "fileName='"] {
        let quote = if attr.ends_with('"') { '"' } else { '\'' };
        let mut rest = text;
        while let Some(at) = rest.find(attr) {
            let start = at + attr.len();
            let Some(end) = rest[start..].find(quote) else { break };
            if let Some(path) = expand(&rest[start..start + end]) {
                out.push(path);
            }
            rest = &rest[start + end..];
        }
    }
    out
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find(open) {
        let start = at + found + open.len();
        let Some(end) = text[start..].find(close) else { break };
        out.push(&text[start..start + end]);
        at = start + end + close.len();
    }
    out
}

/// application.properties 的 `logging.file.name=` 与 yml 的缩进写法。
fn config_log_path(text: &str) -> Option<String> {
    // properties：键可能带前缀，值可能被引号包着。
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        for key in ["logging.file.name", "logging.file.path", "logging.file-name", "logging.file-path"] {
            if let Some(rest) = line.strip_prefix(key) {
                let rest = rest.trim_start();
                let value = rest.trim_start_matches(['=', ':']).trim();
                if !value.is_empty() {
                    if let Some(path) = expand(value) {
                        return Some(path);
                    }
                }
            }
        }
    }

    // yml：logging: → file: → name/path:
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i].trim_end();
        let trimmed = raw.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if key_of(trimmed) == "logging" {
            let outer = indent(raw);
            let mut j = i + 1;
            while j < lines.len() {
                let l2 = lines[j].trim_end();
                let t2 = l2.trim_start();
                if t2.is_empty() || t2.starts_with('#') {
                    j += 1;
                    continue;
                }
                let inner = indent(l2);
                if inner <= outer {
                    break;
                }
                if key_of(t2) == "file" {
                    let mut k = j + 1;
                    while k < lines.len() {
                        let l3 = lines[k].trim_end();
                        let t3 = l3.trim_start();
                        if t3.is_empty() || t3.starts_with('#') {
                            k += 1;
                            continue;
                        }
                        if indent(l3) <= inner {
                            break;
                        }
                        let key = key_of(t3);
                        if key == "name" || key == "path" {
                            if let Some(value) = value_of(t3) {
                                if let Some(path) = expand(&value) {
                                    return Some(path);
                                }
                            }
                        }
                        k += 1;
                    }
                }
                j += 1;
            }
        }
        i += 1;
    }
    None
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn key_of(line: &str) -> &str {
    line.split([':', '=']).next().unwrap_or("").trim()
}

fn value_of(line: &str) -> Option<String> {
    let (_, value) = line.split_once(':')?;
    let value = value.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// `${LOG_PATH:-logs}/app.log` → `logs/app.log`；解析不出来的（没默认值、
/// 带 `%d`/`%i` 时间占位符）返回 None —— 与其猜错路径，不如交给下一路。
fn expand(raw: &str) -> Option<String> {
    let mut text = raw.trim().trim_matches(['"', '\'', '`']).trim().to_string();
    if text.is_empty() || text.contains("<![CDATA[") {
        return None;
    }
    while let Some(start) = text.find("${") {
        let end = text[start..].find('}')? + start;
        let body = &text[start + 2..end];
        let default = body.find(":-").map(|at| body[at + 2..].to_string())?;
        text.replace_range(start..=end, &default);
    }
    if text.contains("%d") || text.contains("%i") || text.contains("*") {
        return None;
    }
    let text = text.trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logback_file_tag() {
        let xml = r#"<appender name="F"><file>${LOG_PATH:-logs}/app.log</file>"#;
        assert_eq!(xml_paths(xml), vec!["logs/app.log".to_string()]);
    }

    #[test]
    fn logback_unknown_variable_is_skipped() {
        let xml = r#"<file>${LOG_PATH}/app.log</file>"#;
        assert!(xml_paths(xml).is_empty());
    }

    #[test]
    fn log4j2_file_name() {
        let xml = r#"<File name="F" fileName="logs/sql.log"><PatternLayout/></File>"#;
        assert_eq!(xml_paths(xml), vec!["logs/sql.log".to_string()]);
    }

    #[test]
    fn rolling_pattern_is_skipped() {
        let xml = r#"<File name="F"><file>logs/app.%d{yyyy-MM-dd}.log</file>"#;
        assert!(xml_paths(xml).is_empty());
    }

    #[test]
    fn yml_logging_file_name() {
        let yml = "server:\n  port: 8080\nlogging:\n  file:\n    name: ./logs/app.log\n  level:\n    com.demo: debug\n";
        assert_eq!(config_log_path(yml), Some("./logs/app.log".to_string()));
    }

    #[test]
    fn yml_logging_file_path() {
        let yml = "logging:\n  file:\n    path: logs\n";
        assert_eq!(config_log_path(yml), Some("logs".to_string()));
    }

    #[test]
    fn properties_logging_file() {
        assert_eq!(
            config_log_path("logging.file.name=logs/app.log\n"),
            Some("logs/app.log".to_string())
        );
    }

    #[test]
    fn yml_without_logging_file_returns_none() {
        assert_eq!(config_log_path("logging:\n  level:\n    root: info\n"), None);
    }

    #[test]
    fn expand_nested_defaults() {
        assert_eq!(expand("${A:-${B:-logs}}/x.log"), Some("logs/x.log".to_string()));
    }
}
