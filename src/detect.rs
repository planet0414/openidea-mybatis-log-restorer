//! 自动找日志文件。
//!
//! 三路来源，按可信度排：
//! 1. **配置**：logback 的 `<file>`、log4j 1.x 的 `<param name="File">` /
//!    `log4j.appender.*.File`、log4j2 的 `fileName`（xml / properties / yaml / json）、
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
    "log/sql.log",
    "log/spring.log",
    "log/all.log",
    "log/debug.log",
    "log/info.log",
    "log/warn.log",
    "log/error.log",
    "log/apiInfo.log",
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
    let scan = configured_paths(&project);
    let mut checks = Vec::new();
    checks.push(if scan.files.is_empty() {
        Check { label: "没找到 logback / log4j 配置文件".into(), ok: false }
    } else {
        Check {
            label: format!("找到 {} 个日志配置：{}", scan.files.len(), short(&scan.files)),
            ok: true,
        }
    });

    let configured: Vec<String> = scan.paths.iter().map(|(rel, _)| rel.clone()).collect();
    checks.push(if configured.is_empty() {
        Check {
            label: if scan.files.is_empty() {
                "没有配置文件可解析".into()
            } else if scan.unreadable > 0 {
                format!("{} 个配置读不出来", scan.unreadable)
            } else {
                "配置里没解析出日志路径".into()
            },
            ok: false,
        }
    } else {
        Check {
            label: format!("配置解析出 {} 个路径：{}", configured.len(), short(&configured)),
            ok: true,
        }
    });

    let mut misses: Vec<String> = Vec::new();
    for (rel, base) in &scan.paths {
        let reason = push(&project, &root, rel, base.as_deref(), "配置", &mut found);
        if !reason.is_empty() && misses.len() < 3 {
            misses.push(format!("{rel} {reason}"));
        }
    }
    if !configured.is_empty() {
        checks.push(if found.is_empty() {
            Check {
                label: format!("路径都打不开（root={}）：{}", tail(&root, 26), misses.join("；")),
                ok: false,
            }
        } else {
            Check { label: format!("打开 {} 个日志文件", found.len()), ok: true }
        });
    }

    // 2) 约定路径
    let before = found.len();
    for rel in CONVENTIONAL {
        let _ = push(&project, &root, rel, None, "约定", &mut found);
    }
    let by_convention = found.len() > before;
    checks.push(Check {
        label: if by_convention {
            "常见路径下找到了日志文件".into()
        } else {
            "logs/、log/、target/logs/ 下没有日志文件".into()
        },
        ok: by_convention,
    });

    // 3) 扫描
    let before = found.len();
    if let Ok(list) = project.find_files("**/*.log", 40) {
        for path in list {
            let rel = relative(&root, &path);
            let _ = push(&project, &root, &rel, None, "扫描", &mut found);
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

/// 探一个候选路径：绝对路径直接用，相对路径先按项目根、再按所在模块根、
/// 最后拼成绝对路径试（宿主的 root-relative 基准不一定就是项目根）。
/// 返回失败原因，空串表示成功。
fn push(
    project: &Project,
    root: &str,
    rel: &str,
    base: Option<&str>,
    origin: &'static str,
    out: &mut Vec<Candidate>,
) -> &'static str {
    let rel = rel.trim().trim_matches(['"', '\'', '`']);
    if rel.is_empty() {
        return "路径为空";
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
        if !root.is_empty() {
            let joined = format!("{}/{}", root.trim_end_matches(['/', '\\']), rel.trim_start_matches("./"));
            if !tries.contains(&joined) {
                tries.push(joined);
            }
        }
    }

    let mut last = "找不到";
    for read_as in tries {
        let Ok(stat) = project.stat(&read_as) else {
            last = "不存在";
            continue;
        };
        if stat.kind != FileKind::File {
            last = "不是普通文件";
            continue;
        }
        if stat.size == 0 {
            last = "空文件";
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
        return "";
    }
    last
}

/// 诊断信息里只放前两个，路径取尾巴（文件名比前缀更有用）。
fn short(items: &[String]) -> String {
    let mut text = items.iter().take(2).map(|p| tail(p, 40)).collect::<Vec<_>>().join("、");
    if items.len() > 2 {
        text.push_str(&format!(" 等 {} 个", items.len()));
    }
    text
}

fn tail(path: &str, n: usize) -> String {
    let text = path.replace('\\', "/");
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= n {
        text
    } else {
        format!("…{}", chars[chars.len() - n..].iter().collect::<String>())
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

/// 认得的日志框架配置：logback（xml / groovy）、log4j 1.x、log4j2
/// （xml / properties / yaml / json）。
const LOG_CONFIG_GLOBS: &[&str] = &[
    "**/logback*.xml",
    "**/logback*.groovy",
    "**/log4j*.xml",
    "**/log4j*.properties",
    "**/log4j*.yaml",
    "**/log4j*.yml",
    "**/log4j*.json",
];

/// `configured_paths` 的扫描结果，诊断信息要区分「没找到配置」和「找到了但读不出来」。
pub struct ConfigScan {
    /// 匹配到的配置文件（宿主给的是绝对路径，可能带反斜杠）。
    pub files: Vec<String>,
    /// 解析出的日志路径，带「按哪个模块根解析」。
    pub paths: Vec<(String, Option<String>)>,
    /// 找到了但读不出来的配置数。
    pub unreadable: usize,
}

/// 从 logback / log4j 1.x / log4j2 / application 里抠出日志路径，附带「按哪个模块根解析」。
fn configured_paths(project: &Project) -> ConfigScan {
    let mut files: Vec<String> = Vec::new();
    let mut paths: Vec<(String, Option<String>)> = Vec::new();
    let mut unreadable = 0;

    for glob in LOG_CONFIG_GLOBS {
        let Ok(list) = project.find_files(glob, 12) else { continue };
        for file in list {
            if files.contains(&file) {
                continue;
            }
            let Ok(text) = project.read_file(&file) else {
                files.push(file);
                unreadable += 1;
                continue;
            };
            files.push(file.clone());
            let base = module_root(project, &file);
            let lower = file.to_ascii_lowercase();
            // XML / Groovy 走标签和属性，properties / yaml / json 走键值行。
            let found = if lower.ends_with(".xml") || lower.ends_with(".groovy") {
                xml_paths(&text)
            } else {
                flat_paths(&text)
            };
            for path in found {
                paths.push((path, base.clone()));
            }
        }
    }

    for glob in ["**/application*.yml", "**/application*.yaml", "**/application*.properties"] {
        let Ok(list) = project.find_files(glob, 12) else { continue };
        for file in list {
            let Ok(text) = project.read_file(&file) else { continue };
            if let Some(path) = config_log_path(&text) {
                paths.push((path, module_root(project, &file)));
            }
        }
    }

    ConfigScan { files, paths, unreadable }
}

/// 配置文件所在的模块根（含 pom.xml / build.gradle 的目录），用于解析相对路径。
/// 宿主给的是绝对路径，Windows 上是反斜杠，先统一掉。
fn module_root(project: &Project, file: &str) -> Option<String> {
    let normalized = file.replace('\\', "/");
    let mut dir = normalized.as_str();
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

/// `<file>…</file>`、log4j2 的 `fileName="…"`、log4j 1.x 的
/// `<param name="File" value="…"/>`。
fn xml_paths(text: &str) -> Vec<String> {
    let vars = xml_properties(text);
    let mut out = Vec::new();
    for body in between(text, "<file>", "</file>") {
        if let Some(path) = expand_with(body, &vars) {
            out.push(path);
        }
    }
    for attr in ["fileName=\"", "fileName='"] {
        let quote = if attr.ends_with('"') { '"' } else { '\'' };
        let mut rest = text;
        while let Some(at) = rest.find(attr) {
            let start = at + attr.len();
            let Some(end) = rest[start..].find(quote) else { break };
            if let Some(path) = expand_with(&rest[start..start + end], &vars) {
                out.push(path);
            }
            rest = &rest[start + end..];
        }
    }
    // log4j 1.x 的 XML 布局：`<param name="File" value="logs/app.log"/>`。
    for tag in between(text, "<param", ">") {
        let Some(name) = attr_value(tag, "name") else { continue };
        if !name.eq_ignore_ascii_case("file") {
            continue;
        }
        if let Some(raw) = attr_value(tag, "value") {
            if let Some(path) = expand_with(&raw, &vars) {
                out.push(path);
            }
        }
    }
    out
}

/// log4j2 的 `<property name="basePath">log</property>` /
/// `<Property name="logDir" value="logs"/>`。
///
/// 这种「先定义变量、appender 里再 `${basePath}/all.log` 引用」是 log4j2
/// 最常见的写法，不建表就一个路径都解析不出来。
fn xml_properties(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let lower = text.to_ascii_lowercase();
    let mut at = 0;
    while let Some(pos) = lower[at..].find("<property") {
        let start = at + pos;
        let Some(close) = text[start..].find('>') else { break };
        let tag_end = start + close;
        at = tag_end + 1;
        let tag = &text[start..tag_end];
        let Some(name) = attr_value(tag, "name") else { continue };
        if let Some(value) = attr_value(tag, "value") {
            out.push((name.trim().to_string(), value.trim().to_string()));
            continue;
        }
        if tag.ends_with('/') {
            continue;
        }
        // 无 value 属性时取标签体：`<property name="x">log</property>`。
        let Some(end) = lower[at..].find("</property") else { break };
        let value = text[at..at + end].trim().to_string();
        at += end;
        if !value.is_empty() {
            out.push((name.trim().to_string(), value));
        }
    }
    out
}

/// 取标签里的属性值：`name="File"` / `name='File'`。
fn attr_value(tag: &str, key: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{key}={quote}");
        if let Some(at) = tag.find(&needle) {
            let start = at + needle.len();
            let end = tag[start..].find(quote)?;
            return Some(tag[start..start + end].to_string());
        }
    }
    None
}

/// properties / yaml / json 里的日志路径键：
/// `log4j.appender.FILE.File=…`（1.x）、`appender.rolling.fileName = …`（2.x）、
/// `fileName: logs/app.log`（yaml）、`"fileName": "logs/app.log"`（json）。
fn flat_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let mut from = 0usize;
        while let Some(pos) = lower[from..].find("file") {
            let at = from + pos;
            from = at + 4;
            // 键必须是 `file` / `fileName`：前面是行首或 . " ' - 空格。
            let before_ok = at == 0
                || matches!(lower.as_bytes()[at - 1], b'.' | b'"' | b'\'' | b'-' | b' ' | b'\t');
            if !before_ok {
                continue;
            }
            let mut after = at + 4;
            if lower[after..].starts_with("name") {
                after += 4;
            }
            // 键后必须跟 : 或 =，否则是 `appender.file.type` 这类子键。
            let rest = line[after..].trim_start_matches([' ', '\t', '"', '\'']);
            if !(rest.starts_with(':') || rest.starts_with('=')) {
                continue;
            }
            if let Some(value) = value_after(rest) {
                // `"File": {…}` 是嵌套对象；`org.apache.log4j.FileAppender` 是
                // 名为 FILE 的 appender 被赋了实现类——都不是路径。
                if value.starts_with('{') || value.starts_with('[') || looks_like_class(&value) {
                    continue;
                }
                if let Some(path) = expand(&value) {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// 值像是 Java 类名：不含路径分隔符，且最后一段以大写字母开头
/// （`org.apache.log4j.FileAppender`、`FileAppender`）。路径末段不会这样。
fn looks_like_class(value: &str) -> bool {
    if value.contains('/') || value.contains('\\') {
        return false;
    }
    value
        .rsplit('.')
        .next()
        .and_then(|last| last.chars().next())
        .map(|c| c.is_ascii_uppercase())
        .unwrap_or(false)
}

/// 取分隔符之后的值：去掉引号、逗号与行尾注释。
fn value_after(rest: &str) -> Option<String> {
    let rest = rest.trim_start_matches([':', '=', ' ', '\t']);
    let rest = rest.trim_end();
    if rest.is_empty() {
        return None;
    }
    let value = if rest.starts_with('"') || rest.starts_with('\'') {
        let quote = rest.chars().next().unwrap();
        rest[1..].split(quote).next().unwrap_or("").to_string()
    } else {
        rest.split([',', '}', ';', '#']).next().unwrap_or("").trim().to_string()
    };
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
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
    expand_with(raw, &[])
}

/// 带变量表的展开。`${basePath}/all.log` 先查表，查不到再看有没有 `:-` 默认值。
/// 变量互相引用会绕死，所以最多展开 8 轮，还剩 `${` 就认输。
fn expand_with(raw: &str, vars: &[(String, String)]) -> Option<String> {
    let mut text = raw.trim().trim_matches(['"', '\'', '`']).trim().to_string();
    if text.is_empty() || text.contains("<![CDATA[") {
        return None;
    }
    for _ in 0..8 {
        let Some(start) = text.find("${") else { break };
        let end = text[start..].find('}').map(|at| at + start)?;
        let body = &text[start + 2..end];
        let value = resolve(body, vars)?;
        text.replace_range(start..=end, &value);
    }
    if text.contains("${") || text.contains("%d") || text.contains("%i") || text.contains("*") {
        return None;
    }
    let text = text.trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// `${basePath}` / `${env:LOG_PATH:-logs}` / `${sys:LOG_PATH:-logs}` → 值。
fn resolve(body: &str, vars: &[(String, String)]) -> Option<String> {
    let body = body
        .strip_prefix("sys:")
        .or_else(|| body.strip_prefix("env:"))
        .unwrap_or(body);
    let (name, default) = match body.find(":-") {
        Some(at) => (&body[..at], Some(&body[at + 2..])),
        None => (body, None),
    };
    if let Some((_, value)) = vars.iter().find(|(key, _)| key == name) {
        return Some(value.clone());
    }
    default.map(str::to_string)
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

    #[test]
    fn log4j1_xml_param_file() {
        let xml = r#"<appender name="FILE" class="org.apache.log4j.FileAppender">
  <param name="File" value="logs/sql.log"/>
  <param name="Append" value="true"/>
</appender>"#;
        assert_eq!(xml_paths(xml), vec!["logs/sql.log".to_string()]);
    }

    #[test]
    fn log4j1_properties_appender_file() {
        let props = "log4j.rootLogger=INFO, FILE\nlog4j.appender.FILE=org.apache.log4j.FileAppender\nlog4j.appender.FILE.File=logs/app.log\n";
        assert_eq!(flat_paths(props), vec!["logs/app.log".to_string()]);
    }

    #[test]
    fn log4j2_properties_appender_file_name() {
        let props = "appender.rolling.type = RollingFile\nappender.rolling.fileName = logs/sql.log\nappender.rolling.filePattern = logs/sql-%d{yyyy-MM-dd}.log\n";
        assert_eq!(flat_paths(props), vec!["logs/sql.log".to_string()]);
    }

    #[test]
    fn log4j2_yaml_file_name() {
        let yml = "Appenders:\n  RollingFile:\n    - name: rolling\n      fileName: logs/app.log\n";
        assert_eq!(flat_paths(yml), vec!["logs/app.log".to_string()]);
    }

    #[test]
    fn log4j2_json_file_name() {
        let json = r#"{"Appenders": {"File": {"name": "f", "fileName": "logs/app.log"}}}"#;
        assert_eq!(flat_paths(json), vec!["logs/app.log".to_string()]);
    }

    /// `appender.file.type = FileAppender` 这类子键不能当成路径。
    #[test]
    fn appender_subkey_is_not_a_path() {
        let props = "appender.file.type = FileAppender\nappender.file.append = false\n";
        assert!(flat_paths(props).is_empty());
    }

    /// `filePattern` 里的时间占位符要跳过，别把滚动模板当路径。
    #[test]
    fn file_pattern_with_date_is_skipped() {
        let props = "appender.file.fileName = logs/app.log\nappender.file.filePattern = logs/app-%d{yyyy-MM-dd}.log\n";
        assert_eq!(flat_paths(props), vec!["logs/app.log".to_string()]);
    }

    /// log4j2 最常见的写法：`<property>` 定义目录，appender 里 `${basePath}` 引用。
    /// 这种以前一个路径都解析不出来。
    #[test]
    fn log4j2_property_tag_body_is_resolved() {
        let xml = r#"<Properties>
    <property name="basePath">log</property>
    <property name="rolling_fileName">${basePath}/all.log</property>
</Properties>
<appenders>
    <RollingFile name="RollingFile" fileName="${rolling_fileName}" filePattern="${basePath}/archives/%d{yyyy-MM}/all-%d{yyyy-MM-dd-HH}-%i.log.gz"/>
</appenders>"#;
        assert_eq!(xml_paths(xml), vec!["log/all.log".to_string()]);
    }

    /// `<Property name="x" value="logs"/>` 自闭合写法。
    #[test]
    fn log4j2_property_value_attribute() {
        let xml = r#"<Properties><Property name="logDir" value="logs"/></Properties>
<RollingFile fileName="${logDir}/sql.log"/>"#;
        assert_eq!(xml_paths(xml), vec!["logs/sql.log".to_string()]);
    }

    /// 变量表里没有、但带 `:-` 默认值，仍然要能展开。
    #[test]
    fn unknown_property_falls_back_to_default() {
        let xml = r#"<RollingFile fileName="${log.path:-logs}/app.log"/>"#;
        assert_eq!(xml_paths(xml), vec!["logs/app.log".to_string()]);
    }

    /// 变量互相引用不能把解析卡死。
    #[test]
    fn property_cycle_gives_up() {
        let xml = r#"<property name="a">${b}</property><property name="b">${a}</property>
<RollingFile fileName="${a}/x.log"/>"#;
        assert!(xml_paths(xml).is_empty());
    }

    /// 六个 appender 共用 `basePath`、每个再套一层自己的 `*_fileName`，
    /// 这是实际项目里最典型的多级别日志配置。
    #[test]
    fn log4j2_shared_base_path_across_appenders() {
        let xml = r#"<Properties>
    <property name="basePath">log</property>
    <property name="rolling_fileName">${basePath}/all.log</property>
    <property name="rolling_filePattern">${basePath}/archives/%d{yyyy-MM}/all-%d{yyyy-MM-dd-HH}-%i.log.gz</property>
    <property name="info_fileName">${basePath}/info.log</property>
    <property name="debug_fileName">${basePath}/debug.log</property>
</Properties>
<appenders>
    <RollingFile name="RollingFile" fileName="${rolling_fileName}" filePattern="${rolling_filePattern}"/>
    <RollingFile name="InfoFile" fileName="${info_fileName}" filePattern="x"/>
    <RollingFile name="DebugFile" fileName="${debug_fileName}" filePattern="x"/>
</appenders>"#;
        assert_eq!(
            xml_paths(xml),
            vec!["log/all.log".to_string(), "log/info.log".to_string(), "log/debug.log".to_string()]
        );
    }
}
