//! MyBatis Log Restorer —— 把 MyBatis 日志还原成可直接执行的 SQL。
//!
//! 两条入口：
//! * 手动：命令 / 面板粘贴 / 编辑器选区；
//! * 实时：盯着一个日志文件（Spring Boot 用 logback 输出到文件），
//!   文件一有新增就增量解析，结果直接推给工具窗口面板。
//!
//! 说明：OpenIDEA 的插件 API 不向插件暴露 Run/Debug 控制台内容
//! （宿主只为插件提供 `set_console_rules` 上色规则），所以「直接读 IDE 控制台」
//! 这条路在平台层面走不通，实时模式只能读日志文件。

mod detect;
mod parse;

use openidea_plugin::{
    Error, Event, EventKind, Invocation, NotificationLevel, Plugin, StatusItem, TextEditor, host,
    views::{View, ViewEvent, Viewport, Views},
};
use parse::{Options, Record};
use serde_json::{Value, json};

const VIEW: &str = "mybatis-log";
/// 实时列表最多保留多少条，超出丢最旧的。
const LIVE_CAP: usize = 60;
/// 历史最多留多少条。
const HISTORY_CAP: usize = 12;
/// 文件小于这个值时从头解析，否则只解析末尾这段。
const LIVE_TAIL: u64 = 256 * 1024;

#[derive(Default)]
struct Main {
    /// 「日志检测」页签的数据：实时监听累积的 SQL。
    records: Vec<Record>,
    source: String,
    /// 「输入转换」页签的数据：粘贴 / 选区 / 剪贴板还原出来的 SQL。
    /// 和实时列表分开存，切页签不会互相覆盖。
    manual: Vec<Record>,
    manual_source: String,
    manual_orphan: usize,
    /// 面板里最后一次的输入，重新打开面板时回填。
    input: String,
    hint: Option<String>,
    orphan: usize,
    /// 正在监听的日志文件绝对路径。
    live_path: Option<String>,
    /// 已经读到文件第几个字节。
    live_offset: u64,
    /// 实时解析的状态：跨多次读取保留没写完的行与待配对语句。
    parser: parse::Parser,
    /// 从文件中间接上时，第一行是半截的，跳过它。
    live_skip_first_line: bool,
    history: Vec<Value>,
    watching: bool,
    /// 这次监听是自动检测接上的（而不是用户点的）。
    auto_attached: bool,
    /// 上一次探测结果，重新打开面板时先摆出来。
    report: Option<detect::Report>,
    /// 用户明确停掉的路径：本次会话不再自动接管它。
    declined: Option<String>,
    /// 用户手动选过的路径，跨会话记住，压过自动探测。
    picked: Option<String>,
    /// 清单里的插件版本，显示在面板标题旁边。
    version: String,
    /// 结果列表的排序：`asc` = 日志原顺序，`desc` = 时间倒序。存 storage，跨会话记住。
    sort: String,
}

impl Main {
    fn options() -> Options {
        Options {
            quote: match host::setting_string("quoteStyle").as_deref() {
                Some("double") => '"',
                _ => '\'',
            },
            null_literal: host::setting_string("nullLiteral").unwrap_or_else(|| "NULL".into()),
            uppercase: host::setting_bool("uppercaseKeywords").unwrap_or(false),
            pretty: host::setting_bool("prettyPrint").unwrap_or(true),
            semicolon: host::setting_bool("semicolon").unwrap_or(false),
        }
    }

    fn config_json(opts: &Options) -> Value {
        json!({
            "quote": opts.quote.to_string(),
            "nullLiteral": opts.null_literal,
            "uppercase": opts.uppercase,
            "pretty": opts.pretty,
            "semicolon": opts.semicolon,
        })
    }

    fn records_json(records: &[Record]) -> Vec<Value> {
        records.iter().map(record_json).collect()
    }

    fn post(&self, msg: Value) {
        let _ = host::post_view_message(VIEW, &msg.to_string());
    }

    fn status(&self) {
        let count = if self.watching { self.records.len() } else { self.manual.len() };
        let text = if self.watching {
            format!("SQL ● {count}")
        } else if count == 0 {
            "SQL ⏸".to_string()
        } else {
            format!("SQL · {count}")
        };
        host::set_status_item(
            "live",
            &StatusItem {
                text,
                tooltip: Some(match &self.live_path {
                    Some(p) if self.watching => format!("正在监听 {p}"),
                    _ => "MyBatis Log Restorer：点击开始检测日志文件".into(),
                }),
                command: Some(if self.watching { "stop-watch".into() } else { "watch-log".into() }),
            },
        );
    }

    /// 解析一段日志，结果放进「输入转换」页签。
    fn restore(&mut self, text: &str, source: &str) {
        let opts = Main::options();
        let parsed = parse::parse_log(text, &opts);
        self.manual_orphan = parsed.orphan_sql;
        self.hint = parsed.hint.clone();
        self.input = text.to_string();
        self.manual_source = source.to_string();
        self.manual = parsed.records;
        if !self.manual.is_empty() {
            self.remember(text);
        }
        self.status();
        self.post(json!({
            "op": "result",
            "tab": "manual",
            "records": Main::records_json(&self.manual),
            "orphanSql": self.manual_orphan,
            "hint": self.hint,
            "source": self.manual_source,
            "input": self.input,
            "history": self.history,
        }));
    }

    /// 记一条历史，连续的重复输入只保留一条。
    fn remember(&mut self, text: &str) {
        let cap = host::setting("maxHistory")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(10)
            .clamp(1, 30)
            .min(HISTORY_CAP);
        let entry = json!({
            "input": text.chars().take(20_000).collect::<String>(),
            "sql": self.manual.first().map(|r| r.sql.clone()).unwrap_or_default(),
            "kind": self.manual.first().map(|r| r.kind.label()).unwrap_or("SQL"),
            "count": self.manual.len(),
        });
        if let Some(first) = self.history.first() {
            if first.get("input").and_then(|v| v.as_str()) == entry.get("input").and_then(|v| v.as_str()) {
                return;
            }
        }
        self.history.insert(0, entry);
        self.history.truncate(cap);
        let _ = host::storage::set("history", &Value::Array(self.history.clone()).to_string());
    }

    fn load_history(&mut self) {
        self.history = host::storage::get("history")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<Value>>(&raw).ok())
            .unwrap_or_default();
    }

    /// 选中文本；没有选区时取整个文档。编辑器没打开时返回空串。
    fn editor_text(ctx: &Invocation) -> Option<(String, TextEditor)> {
        let editor = ctx.editor()?;
        let doc = editor.document().ok()?;
        let selected = editor
            .selections()
            .ok()
            .and_then(|ranges| ranges.first().and_then(|r| doc.text_in(*r)).map(|s| s.to_string()))
            .filter(|s| !s.trim().is_empty());
        Some((selected.unwrap_or_else(|| doc.text.clone()), editor))
    }

    /// 监听目标：让用户选一个日志文件。返回绝对路径。
    ///
    /// 设置里原来有个 `logPath` 可以预先填路径，但和「自动检测 + 更换检测日志」
    /// 重复，删掉之后这里只剩弹框一条路。
    fn watch_target(&self) -> Result<String, Error> {
        host::pick_file(
            "选择要实时检测的 MyBatis 日志文件",
            &openidea_plugin::FileDialog {
                filters: vec![openidea_plugin::FileFilter {
                    name: "日志".into(),
                    extensions: vec!["log".into(), "txt".into(), "out".into()],
                }],
                ..Default::default()
            },
        )?
        .ok_or(Error::Cancelled)
    }

    /// 用户点了「开始检测」：先续听上一次的文件，没有才选文件。
    fn start_watch(&mut self, ctx: &Invocation) -> Result<String, Error> {
        // 刚停掉（或上次会话停掉）的文件还在：直接接着读，不再弹文件框。
        // 想换别的文件走面板上的「更换检测日志」。
        if !self.watching {
            if let Some(last) = self.live_path.clone() {
                if readable_via_project(ctx, &last) {
                    self.declined = None;
                    let resumed = self.attach(ctx, &last, false);
                    if resumed.is_ok() {
                        host::notify(
                            NotificationLevel::Info,
                            "MyBatis Log Restorer",
                            &format!("继续监听 {last}"),
                        );
                    }
                    return resumed;
                }
            }
        }

        let path = self.watch_target()?;
        let _ = host::storage::set("picked_path", &path);
        self.picked = Some(path.clone());
        self.declined = None;
        let result = self.attach(ctx, &path, false);
        if result.is_ok() {
            host::notify(NotificationLevel::Info, "MyBatis Log Restorer", &format!("开始实时监听 {path}"));
        }
        result
    }

    /// 开始监听指定路径。已监听就重新对齐偏移。
    fn attach(&mut self, ctx: &Invocation, path: &str, auto: bool) -> Result<String, Error> {
        let path = path.to_string();
        let project = ctx.project();
        // 先确认文件能读到，免得监听一个永远读不了的路径。
        let inside_project = readable_via_project(ctx, &path);
        let size = if inside_project {
            project.as_ref().expect("probed").stat(&path).map_err(|e| read_error(&path, &e))?.size
        } else {
            host::fs::stat(&path).map_err(|e| read_error(&path, &e))?.size
        };

        host::subscribe(EventKind::FilesChanged)?;
        host::subscribe(EventKind::WatchedFilesChanged)?;
        if !inside_project {
            host::watch_paths(&[path.as_str()])?;
        }

        self.watching = true;
        self.auto_attached = auto;
        self.live_path = Some(path.clone());
        self.records.clear();
        self.live_offset = if size > LIVE_TAIL { size - LIVE_TAIL } else { 0 };
        // 换文件等于换上下文：清掉上一次的待配对语句与半行。
        self.parser.reset();
        self.live_skip_first_line = self.live_offset > 0;
        let _ = host::storage::set("watch_path", &path);
        let _ = host::storage::set("watch_offset", &self.live_offset.to_string());
        self.status();

        // 把已有的尾部内容先解析一遍，面板不会空着等新日志。
        let added = self.consume(&path, inside_project, project.as_ref())?;
        self.post(json!({
            "op": "watching",
            "path": path,
            "auto": auto,
            "records": Main::records_json(&self.records),
            "added": added,
        }));
        Ok(format!("正在监听 {path}"))
    }

    fn stop_watch(&mut self) {
        self.watching = false;
        self.auto_attached = false;
        // 用户是明确停掉的：本次会话别再自动接管同一个文件。
        self.declined = self.live_path.clone();
        let _ = host::storage::set("watch_path", "");
        self.status();
        // 带上刚停掉的文件：面板要显示「已停止检测 · app.log」，并把「更换检测日志」留着。
        self.post(json!({
            "op": "stopped",
            "path": self.live_path.clone().unwrap_or_default(),
            "declined": self.declined.clone().unwrap_or_default(),
        }));
        host::notify(NotificationLevel::Info, "MyBatis Log Restorer", "已停止实时监听");
    }

    /// 面板打开或点「重新检测」时跑一次：先探测，再决定要不要自动接管。
    fn probe(&mut self, ctx: &Invocation) {
        let report = detect::probe(ctx);

        let mut auto_ok = false;
        if !self.watching && auto_detect() {
            let picked = self
                .picked
                .clone()
                .filter(|p| ctx.project().map(|pr| pr.stat(p).is_ok()).unwrap_or(false))
                .filter(|p| !self.is_declined(p));
            let chosen = picked
                .map(|p| (p, false))
                .or_else(|| best_candidate(&report, self.declined.as_deref()).map(|c| (c.read_as.clone(), true)));
            if let Some((path, auto)) = chosen {
                auto_ok = self.attach(ctx, &path, auto).is_ok();
            }
        }

        self.post(json!({
            "op": "detected",
            "auto": auto_ok,
            "watching": self.watching,
            "path": self.live_path.clone().unwrap_or_default(),
            "autoDetect": auto_detect(),
            "report": report.to_json(),
        }));
        self.report = Some(report);
    }

    fn is_declined(&self, path: &str) -> bool {
        self.declined.as_deref().map(|d| same_file(d, path)).unwrap_or(false)
    }

    fn load_picked(&mut self) {
        self.picked = host::storage::get("picked_path").ok().flatten().filter(|p| !p.trim().is_empty());
    }

    /// 排序偏好跟着插件存储走，面板重建、换项目都还在。
    fn load_sort(&mut self) {
        self.sort = host::storage::get("sort_mode")
            .ok()
            .flatten()
            .filter(|s| s == "desc")
            .unwrap_or_else(|| "asc".into());
    }

    fn set_sort(&mut self, mode: &str) {
        self.sort = if mode == "desc" { "desc".into() } else { "asc".into() };
        let _ = host::storage::set("sort_mode", &self.sort);
    }

    /// 弹文件选择框，选中就接管并记成手动选择。
    fn pick_dialog(&mut self, ctx: &Invocation) {
        let picked = host::pick_file(
            "选择要实时监听的 MyBatis 日志文件",
            &openidea_plugin::FileDialog {
                filters: vec![openidea_plugin::FileFilter {
                    name: "日志".into(),
                    extensions: vec!["log".into(), "txt".into(), "out".into()],
                }],
                ..Default::default()
            },
        );
        match picked {
            Ok(Some(path)) => self.pick(ctx, &path),
            Ok(None) => {}
            Err(Error::Cancelled) => {}
            Err(e) => self.post(json!({ "op": "error", "message": format!("无法选择文件：{e}") })),
        }
    }

    /// 把用户点选的候选记成手动选择，之后永久优先。
    fn pick(&mut self, ctx: &Invocation, path: &str) {
        if path.trim().is_empty() {
            return;
        }
        let _ = host::storage::set("picked_path", path);
        self.picked = Some(path.to_string());
        self.declined = None;
        if let Err(e) = self.attach(ctx, path, false) {
            self.post(json!({ "op": "error", "message": format!("无法监听：{e}") }));
        }
    }

    /// 读取文件新增的字节，解析后追加到实时列表。返回新增条数。
    fn consume(
        &mut self,
        path: &str,
        inside_project: bool,
        project: Option<&openidea_plugin::Project>,
    ) -> Result<usize, Error> {
        let size = if inside_project {
            project.ok_or_else(|| Error::NotFound("project".into()))?.stat(path).map_err(|e| read_error(path, &e))?.size
        } else {
            host::fs::stat(path).map_err(|e| read_error(path, &e))?.size
        };
        if size < self.live_offset {
            // 日志轮转或被截断，从头再来；上一次的待配对语句也不再属于这个文件。
            self.live_offset = 0;
            self.parser.reset();
            self.live_skip_first_line = false;
        }
        if size <= self.live_offset {
            return Ok(0);
        }
        let text = if inside_project {
            project.ok_or_else(|| Error::NotFound("project".into()))?.read_file(path).map_err(|e| read_error(path, &e))?
        } else {
            host::fs::read_file(path).map_err(|e| read_error(path, &e))?
        };
        let mut start = self.live_offset as usize;
        if start > text.len() {
            start = 0;
        }
        while start < text.len() && !text.is_char_boundary(start) {
            start += 1;
        }
        let mut chunk = &text[start..];
        self.live_offset = size;

        // 从文件中间接上时，第一行只有后半截，丢掉，免得解析出残缺的日志行。
        if self.live_skip_first_line {
            match chunk.find('\n') {
                Some(i) => {
                    chunk = &chunk[i + 1..];
                    self.live_skip_first_line = false;
                }
                None => return Ok(0),
            }
        }

        let opts = Main::options();
        let feed = self.parser.feed(chunk, &opts);
        if feed.records.is_empty() {
            return Ok(0);
        }
        let added = feed.records.len();
        self.records.extend(feed.records);
        if self.records.len() > LIVE_CAP {
            let drop = self.records.len() - LIVE_CAP;
            self.records.drain(0..drop);
        }
        self.source = "live".into();
        self.status();
        Ok(added)
    }

    fn push_live(&self) {
        self.post(json!({
            "op": "live",
            "path": self.live_path.clone().unwrap_or_default(),
            "records": Main::records_json(&self.records),
        }));
    }

    /// 读一次新增内容。事件和面板轮询都走这里：文件被 gitignore / 文件监视器
    /// 过滤掉时不发事件，靠轮询兜底。
    fn tick(&mut self, ctx: &Invocation) {
        if !self.watching {
            return;
        }
        let Some(path) = self.live_path.clone() else {
            return;
        };
        let project = ctx.project();
        let inside = readable_via_project(ctx, &path);
        match self.consume(&path, inside, project.as_ref()) {
            Ok(0) => {}
            Ok(_) => self.push_live(),
            Err(e) => {
                let _ = host::log(openidea_plugin::LogLevel::Warn, &format!("读取 {path} 失败: {e}"));
            }
        }
    }

    fn clear_all(&mut self) {
        self.records.clear();
        self.manual.clear();
        self.manual_orphan = 0;
        self.manual_source.clear();
        self.source.clear();
        self.input.clear();
        self.hint = None;
        self.orphan = 0;
        self.history.clear();
        let _ = host::storage::set("history", "[]");
        self.status();
        self.post(json!({ "op": "cleared" }));
    }

    fn state(&self) -> Value {
        let opts = Main::options();
        json!({
            "op": "state",
            "version": self.version,
            "config": Main::config_json(&opts),
            "records": Main::records_json(&self.records),
            "orphanSql": self.orphan,
            "manualRecords": Main::records_json(&self.manual),
            "manualOrphan": self.manual_orphan,
            "manualSource": self.manual_source,
            "hint": self.hint,
            "source": self.source,
            "input": self.input,
            "history": self.history,
            "watching": self.watching,
            "auto": self.auto_attached,
            "autoDetect": auto_detect(),
            "picked": self.picked.clone().unwrap_or_default(),
            "declined": self.declined.clone().unwrap_or_default(),
            "report": self.report.as_ref().map(|r| r.to_json()),
            "path": self.live_path.clone().unwrap_or_default(),
            "sort": self.sort,
        })
    }

    /// 面板发来的操作。
    fn on_message(&mut self, raw: &str, ctx: &Invocation) {
        let Ok(msg) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let op = msg.get("op").and_then(|v| v.as_str()).unwrap_or("");
        match op {
            "ready" => {
                self.load_history();
                self.load_picked();
                self.load_sort();
                // 先把缓存里的结果摆出来，探测结果回来再替换状态条。
                self.post(self.state());
                self.probe(ctx);
            }
            "sort" => {
                let mode = msg.get("sort").and_then(|v| v.as_str()).unwrap_or("");
                self.set_sort(mode);
            }
            "redetect" => self.probe(ctx),
            "attach" => {
                let path = msg.get("path").and_then(|v| v.as_str()).unwrap_or("");
                self.pick(ctx, path);
            }
            "restore" => {
                let text = msg.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let source = msg.get("source").and_then(|v| v.as_str()).unwrap_or("panel");
                if text.trim().is_empty() {
                    self.post(json!({ "op": "error", "message": "先粘贴日志" }));
                    return;
                }
                self.restore(text, source);
            }
            "paste" => match host::read_clipboard() {
                Ok(c) => self.post(json!({ "op": "clipboard", "text": c.text.unwrap_or_default() })),
                Err(Error::Denied(_)) => {
                    self.post(json!({ "op": "error", "message": "没有「读取剪贴板」权限，可直接在面板里 Ctrl+V" }))
                }
                Err(e) => self.post(json!({ "op": "error", "message": e.to_string() })),
            },
            "from-editor" => match Self::editor_text(ctx) {
                Some((text, _)) => {
                    if text.trim().is_empty() {
                        self.post(json!({ "op": "error", "message": "编辑器里没有内容" }));
                    } else {
                        self.restore(&text, "selection");
                        self.post(json!({ "op": "clipboard", "text": text }));
                    }
                }
                None => self.post(json!({ "op": "error", "message": "没有打开的编辑器" })),
            },
            "copy" => {
                let text = msg.get("text").and_then(|v| v.as_str()).unwrap_or("");
                match host::copy_to_clipboard(text) {
                    Ok(()) => self.post(json!({ "op": "copied" })),
                    Err(e) => self.post(json!({ "op": "error", "message": e.to_string() })),
                }
            }
            "open-settings" => {
                let _ = host::open_settings(None);
            }
            "clear" => self.clear_all(),
            "history-clear" => {
                self.history.clear();
                let _ = host::storage::set("history", "[]");
            }
            "watch" => {
                if let Err(e) = self.start_watch(ctx) {
                    if !matches!(e, Error::Cancelled) {
                        self.post(json!({ "op": "error", "message": format!("无法监听：{e}") }));
                    }
                }
            }
            // 「换一个」：不看设置里的路径，直接弹选择框。
            "pick" => self.pick_dialog(ctx),
            "stop-watch" => self.stop_watch(),
            // 面板每 1.5 秒问一次，文件监视器没发事件时也能滚出来。
            "poll" => self.tick(ctx),
            _ => {}
        }
    }
}

/// 自动检测开关。老版本没有这个设置项 → 默认开。
fn auto_detect() -> bool {
    host::setting_bool("autoDetect").unwrap_or(true)
}

/// 挑一个「不用问用户就能接管」的目标：
/// 只有一个候选就用它（可能还没写 SQL，接管后等着）；多个候选时，
/// 只有恰有一个含 MyBatis 日志才算确定，否则交给用户点。
fn best_candidate<'a>(
    report: &'a detect::Report,
    declined: Option<&str>,
) -> Option<&'a detect::Candidate> {
    let usable: Vec<&detect::Candidate> = report
        .candidates
        .iter()
        .filter(|c| c.has_sql && declined.map(|d| !same_file(d, &c.read_as)).unwrap_or(true))
        .collect();
    if report.candidates.len() == 1 {
        let only = &report.candidates[0];
        if declined.map(|d| same_file(d, &only.read_as)).unwrap_or(false) {
            return None;
        }
        return Some(only);
    }
    if usable.len() == 1 {
        return Some(usable[0]);
    }
    None
}

/// 两个路径是不是同一个文件。用户手动选的是绝对路径，探测结果可能是
/// 项目内相对路径，直接比字符串会漏。
fn same_file(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        s.replace('\\', "/").trim_end_matches('/').to_lowercase()
    }
    let (a, b) = (norm(a), norm(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.ends_with(&format!("/{b}")) || b.ends_with(&format!("/{a}"))
}

/// 这个路径能不能用 project 接口读：能（stat 成功）就走 `project.read`，
/// 读不了再用 `fs.read`。不靠字符串比前缀——项目根在 Windows 上可能带
/// `\\?\` 前缀或大小写差异，比前缀会误判成「项目外」。
fn readable_via_project(ctx: &Invocation, path: &str) -> bool {
    ctx.project().map(|p| p.stat(path).is_ok()).unwrap_or(false)
}

/// 两侧都读不到时给出能照着做的错误，而不是一句 permission denied。
fn read_error(path: &str, e: &Error) -> Error {
    Error::Failed(format!(
        "读不到 {path}（{e}）。日志在项目目录内时，需要授权 project.read；\
         在项目外时，插件只能读申请过 fs.read 的目录（用户主目录已申请）"
    ))
}

fn record_json(r: &Record) -> Value {
    json!({
        "kind": r.kind.label(),
        "sql": r.sql,
        "prepared": r.prepared,
        "logger": r.logger,
        "time": r.time,
        "rows": r.rows,
        "updates": r.updates,
        "warnings": r.warnings,
        "params": r.params.iter().map(|p| json!({
            "raw": p.raw,
            "ty": p.ty,
            "rendered": p.rendered,
        })).collect::<Vec<_>>(),
    })
}

impl Plugin for Main {
    fn activate(&mut self, ctx: &openidea_plugin::Context) -> Result<(), Error> {
        // 版本号由宿主从 plugin.toml 读出来交给插件，面板直接显示它，
        // 不用在 HTML 里再写一份，避免两处对不上。
        self.version = ctx.plugin_version.clone();
        host::subscribe(EventKind::FilesChanged)?;
        host::subscribe(EventKind::WatchedFilesChanged)?;
        self.load_history();
        self.load_picked();
        self.load_sort();
        if let Ok(Some(path)) = host::storage::get("watch_path") {
            if !path.is_empty() {
                self.live_path = Some(path);
            }
        }
        self.status();
        Ok(())
    }

    fn run_command(&mut self, id: &str, ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            "restore-selection" => {
                let Some((text, _)) = Self::editor_text(ctx) else {
                    return Err("没有打开的编辑器：先在面板里粘贴日志，或打开日志文件".into());
                };
                if text.trim().is_empty() {
                    return Err("选中的内容是空的".into());
                }
                self.restore(&text, "selection");
                let _ = host::reveal_view(VIEW);
                Ok(Some(format!("已还原 {} 条 SQL", self.manual.len())))
            }
            "restore-clipboard" => {
                let text = host::read_clipboard()?.text.unwrap_or_default();
                if text.trim().is_empty() {
                    return Err("剪贴板里没有文本".into());
                }
                self.restore(&text, "clipboard");
                let _ = host::reveal_view(VIEW);
                Ok(Some(format!("已从剪贴板还原 {} 条 SQL", self.manual.len())))
            }
            "watch-log" => {
                self.start_watch(ctx)?;
                let _ = host::reveal_view(VIEW);
                Ok(None)
            }
            "stop-watch" => {
                self.stop_watch();
                Ok(None)
            }
            "clear" => {
                self.clear_all();
                Ok(None)
            }
            "open-settings" => {
                host::open_settings(None)?;
                Ok(None)
            }
            other => Err(Error::NotFound(format!("command {other}"))),
        }
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        if !self.watching {
            return;
        }
        let touched = events
            .iter()
            .any(|e| matches!(e, Event::FilesChanged(_) | Event::WatchedFilesChanged(_)));
        if touched {
            self.tick(ctx);
        }
    }
}

impl Views for Main {
    fn render(&mut self, _view: &str, _viewport: Option<Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        // 网页视图自己画界面，这里只是占位。
        Ok(View::message("MyBatis Log Restorer"))
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if let ViewEvent::Message(raw) = event {
            self.on_message(&raw, ctx);
        }
        Ok(())
    }
}

openidea_plugin::register_plugin!(Main, views);
