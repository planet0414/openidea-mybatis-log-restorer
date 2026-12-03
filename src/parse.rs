//! MyBatis 日志解析：把 `Preparing` / `Parameters` 还原成可执行的 SQL。
//!
//! 只做纯文本计算，不接触宿主 API，方便单测。

/// 还原选项，来自插件设置。
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// 字符串参数用哪种引号：`'` 或 `"`。
    pub quote: char,
    /// null 的写法：`NULL` / `null`。
    pub null_literal: String,
    /// 把 SQL 关键字转成大写。
    pub uppercase: bool,
    /// 按子句换行美化。
    pub pretty: bool,
    /// 末尾补分号。
    pub semicolon: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            quote: '\'',
            null_literal: "NULL".into(),
            uppercase: false,
            pretty: true,
            semicolon: false,
        }
    }
}

/// SQL 语句类型，用于面板上的徽章与筛选。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Select,
    Insert,
    Update,
    Delete,
    Other,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Select => "SELECT",
            Kind::Insert => "INSERT",
            Kind::Update => "UPDATE",
            Kind::Delete => "DELETE",
            Kind::Other => "SQL",
        }
    }
}

/// 一个参数：日志里的原文、声明的 Java 类型、回填后的 SQL 字面量。
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub raw: String,
    pub ty: String,
    pub rendered: String,
    pub quoted: bool,
}

/// 一条还原好的语句。
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub sql: String,
    pub prepared: String,
    pub params: Vec<Param>,
    pub kind: Kind,
    /// `<== Total: n` 的行数。
    pub rows: Option<u64>,
    /// `<== Updates: n` 的影响行数。
    pub updates: Option<u64>,
    pub warnings: Vec<String>,
    /// logger 名字，用于分组显示。
    pub logger: String,
    /// 日志行前缀里的时间戳，如 `2026-12-03 12:00:00.123`；取不到就是空串。
    pub time: String,
}

/// 一次解析的完整结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Parsed {
    pub records: Vec<Record>,
    /// 只看到 Preparing 却等不到 Parameters 的语句数。
    pub orphan_sql: usize,
    /// 没有任何记录时给用户的提示。
    pub hint: Option<String>,
}

/// 一条还没等到 Parameters 的语句。按「线程 + logger」分开存，免得并发日志串台。
struct Pending {
    key: String,
    prepared: String,
    logger: String,
    thread: String,
    time: String,
}

/// 一次喂入文本后的新增结果。
#[derive(Debug, Default)]
pub struct Feed {
    pub records: Vec<Record>,
    /// 配不上对的 Preparing / Parameters 行数。
    pub orphan: usize,
}

/// 有状态的解析器：跨多次读取保留没写完的行和待配对语句。
///
/// 实时监听时一行日志不保证一次写入、一次读完，所以增量解析必须记住上一条
/// Preparing。换文件或日志轮转时调 `reset`。
#[derive(Default)]
pub struct Parser {
    /// 还没读到换行符的半行。
    tail: String,
    pending: Vec<Pending>,
}

impl Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// 清空中间状态。
    pub fn reset(&mut self) {
        self.tail.clear();
        self.pending.clear();
    }

    /// 喂入新读到的文本，返回已经配成对的记录；不完整的行留在内部。
    pub fn feed(&mut self, chunk: &str, opts: &Options) -> Feed {
        self.tail.push_str(chunk);
        let mut out = Feed::default();
        let mut done = 0usize;
        while let Some(i) = self.tail[done..].find('\n') {
            let end = done + i;
            let line = self.tail[done..end].trim_end_matches('\r').to_string();
            self.one_line(&line, &mut out, opts);
            done = end + 1;
        }
        if done > 0 {
            self.tail.drain(..done);
        }
        out
    }

    /// 输入到此为止：把没有换行符的尾巴也处理掉，剩下的待配对语句记成孤儿。
    pub fn finish(&mut self, opts: &Options) -> Feed {
        let mut out = Feed::default();
        let tail = std::mem::take(&mut self.tail);
        if !tail.is_empty() {
            let line = tail.trim_end_matches('\r').to_string();
            self.one_line(&line, &mut out, opts);
        }
        out.orphan += self.pending.len();
        self.pending.clear();
        out
    }

    fn one_line(&mut self, line: &str, out: &mut Feed, opts: &Options) {
        let Some((marker, payload, head)) = classify(line) else {
            // 日志里可能夹着异常栈；认不出标记就跳过。
            return;
        };
        match marker {
            Marker::Preparing => {
                let key = head.key();
                // 同一线程又来一条 Preparing：上一条缺参数，记一次。
                if self.pending.iter().any(|p| p.key == key) {
                    out.orphan += 1;
                    self.pending.retain(|p| p.key != key);
                }
                self.pending.push(Pending {
                    key,
                    prepared: payload.trim().to_string(),
                    logger: head.logger,
                    thread: head.thread,
                    time: head.time,
                });
            }
            Marker::Parameters => {
                let Some(idx) = self.match_pending(&head) else {
                    out.orphan += 1;
                    return;
                };
                let p = self.pending.remove(idx);
                // 用 SQL 的占位符数量给参数切分做交叉校验：
                // `null, hello(String)` 到底是「NULL + 'hello'」还是「'null, hello'」，
                // 只有占位符个数能说清。
                let params = parse_params(&payload, count_slots(&p.prepared));
                // 时间优先取 Preparing 行的，没有就用 Parameters 行的。
                let ts = if p.time.is_empty() { head.time } else { p.time };
                out.records.push(build(&p.prepared, &p.logger, ts, params, opts));
            }
            Marker::Total => {
                if let Some(last) = out.records.last_mut() {
                    last.rows = leading_number(&payload);
                }
            }
            Marker::Updates => {
                if let Some(last) = out.records.last_mut() {
                    last.updates = leading_number(&payload);
                }
            }
        }
    }

    /// 这条 Parameters 该配哪条 Preparing。
    ///
    /// 先按「线程 + logger」精确匹配；对不上时，只有上下文不冲突才允许退化匹配。
    /// 线程或 logger 两边都已知且不同，说明这条参数属于窗口外的另一个请求
    /// （截取日志、从文件尾部接入监听时很常见），宁可拒绝也不能拼上去。
    fn match_pending(&self, head: &Head) -> Option<usize> {
        let key = head.key();
        if let Some(i) = self.pending.iter().position(|p| p.key == key) {
            return Some(i);
        }
        if self.pending.len() != 1 {
            return None;
        }
        let p = &self.pending[0];
        let thread_conflict =
            !head.thread.is_empty() && !p.thread.is_empty() && head.thread != p.thread;
        let logger_conflict =
            !head.logger.is_empty() && !p.logger.is_empty() && head.logger != p.logger;
        if thread_conflict || logger_conflict {
            return None;
        }
        Some(0)
    }
}

/// 解析整段日志文本（粘贴、选区、剪贴板这些一次性输入）。
pub fn parse_log(text: &str, opts: &Options) -> Parsed {
    let mut parser = Parser::new();
    let mut feed = parser.feed(text, opts);
    let rest = parser.finish(opts);
    feed.records.extend(rest.records);
    feed.orphan += rest.orphan;

    let mut out = Parsed { records: feed.records, orphan_sql: feed.orphan, hint: None };
    if out.records.is_empty() {
        out.hint = Some(if out.orphan_sql > 0 {
            "只找到 Preparing 行，缺少对应的 Parameters 行。请连同参数行一起复制。".into()
        } else {
            "没找到 MyBatis 日志。需要包含 “==>  Preparing:” 和 “==> Parameters:” 两种行。".into()
        });
    }
    out
}

enum Marker {
    Preparing,
    Parameters,
    Total,
    Updates,
}

/// 一行日志前缀里认出来的信息：logger、线程、时间。
struct Head {
    logger: String,
    thread: String,
    time: String,
}

impl Head {
    /// 配对键：线程 + logger。两者都取不到时是空键，退化成「全局一条待配对」。
    fn key(&self) -> String {
        format!("{}\u{1f}{}", self.thread, self.logger)
    }
}

/// 从一行日志里认出标记，并剥掉时间戳、线程、logger 前缀。
fn classify(line: &str) -> Option<(Marker, String, Head)> {
    let trimmed = line.trim_start();
    // log4j2 的 JSON 布局：先取出 message 字段，再按普通行解析。
    if trimmed.starts_with('{') {
        let msg = json_message(trimmed)?;
        let logger = json_field(trimmed, "loggerName").unwrap_or_default();
        let thread = ["threadName", "thread"].iter().find_map(|k| json_field(trimmed, k)).unwrap_or_default();
        let time = ["@timestamp", "timestamp", "time", "instant"]
            .iter()
            .find_map(|k| json_field(trimmed, k))
            .map(|v| clean_time(&v))
            .unwrap_or_default();
        let (m, payload, mut head) = classify(&msg)?;
        if head.logger.is_empty() {
            head.logger = logger;
        }
        if head.thread.is_empty() {
            head.thread = thread;
        }
        if !time.is_empty() {
            head.time = time;
        }
        return Some((m, payload, head));
    }

    let markers = [
        ("Preparing:", Marker::Preparing),
        ("Parameters:", Marker::Parameters),
        ("Total:", Marker::Total),
        ("Updates:", Marker::Updates),
    ];
    for (needle, marker) in markers {
        if let Some(idx) = line.find(needle) {
            let rest = &line[idx + needle.len()..];
            let prefix = &line[..idx];
            let head =
                Head { logger: logger_name(prefix), thread: thread_name(prefix), time: timestamp(prefix) };
            return Some((marker, rest.to_string(), head));
        }
    }
    None
}

/// 日志前缀里的线程名：取最后一个形如 `[nio-8080-exec-1]` 的方括号内容。
fn thread_name(prefix: &str) -> String {
    let mut found = String::new();
    let mut rest = prefix;
    while let Some(i) = rest.find('[') {
        let after = &rest[i + 1..];
        let Some(j) = after.find(']') else { break };
        let inner = &after[..j];
        if !inner.is_empty() && inner.len() <= 64 && !inner.contains(' ') && !inner.contains('[') {
            found = inner.to_string();
        }
        rest = &after[j + 1..];
    }
    found
}

/// 日志前缀里取 logger 名：优先挑形如 `c.a.m.UserMapper.selectById` 的最后一个词。
fn logger_name(prefix: &str) -> String {
    let tail = match prefix.rfind(']') {
        Some(i) => &prefix[i + 1..],
        None => prefix,
    };
    let cleaned = tail.trim().trim_end_matches(':').trim();
    let candidate = cleaned
        .split_whitespace()
        .rev()
        .find(|w| {
            w.len() > 3
                && w.contains('.')
                && w.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '$'))
        })
        .unwrap_or("");
    if candidate.is_empty() {
        cleaned.trim_matches(['<', '=', '>', '-', ':', ' ']).to_string()
    } else {
        candidate.to_string()
    }
}

/// 日志前缀里的时间戳。支持 `2026-12-03 12:00:00.123`、`2026-12-03T12:00:00,123+08:00`、
/// `[12:00:00.123]` 这几种常见写法；只有时间没有日期时只返回时间部分。
fn timestamp(prefix: &str) -> String {
    let bytes = prefix.as_bytes();
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        let seg = &bytes[i..i + 8];
        let is_hms = seg[2] == b':'
            && seg[5] == b':'
            && seg[0].is_ascii_digit()
            && seg[1].is_ascii_digit()
            && seg[3].is_ascii_digit()
            && seg[4].is_ascii_digit()
            && seg[6].is_ascii_digit()
            && seg[7].is_ascii_digit();
        if !is_hms {
            i += 1;
            continue;
        }

        // 前面紧跟 `yyyy-MM-dd` 时把日期一起带上。
        let mut start = i;
        if i >= 11 {
            let d = &bytes[i - 11..i - 1];
            let looks_date = d[4] == b'-'
                && d[7] == b'-'
                && d[0..4].iter().all(|c| c.is_ascii_digit())
                && d[5..7].iter().all(|c| c.is_ascii_digit())
                && d[8..10].iter().all(|c| c.is_ascii_digit())
                && matches!(bytes[i - 1], b' ' | b'T');
            if looks_date {
                start = i - 11;
            }
        }

        // 往后吃小数秒与时区。
        let mut end = i + 8;
        if end < bytes.len() && matches!(bytes[end], b'.' | b',') {
            let mut j = end + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > end + 1 {
                end = j;
            }
        }
        if end < bytes.len() && matches!(bytes[end], b'+' | b'-') && end + 6 <= bytes.len() {
            let z = &bytes[end + 1..end + 6];
            if z[2] == b':' && z[0].is_ascii_digit() && z[1].is_ascii_digit() && z[3].is_ascii_digit() && z[4].is_ascii_digit() {
                end += 6;
            }
        } else if end < bytes.len() && bytes[end] == b'Z' {
            end += 1;
        }

        if prefix.is_char_boundary(start) && prefix.is_char_boundary(end) {
            return prefix[start..end].replace('T', " ");
        }
        i += 1;
    }
    String::new()
}

/// JSON 布局里的时间字段统一成 `2026-12-03 12:00:00.123`。
fn clean_time(v: &str) -> String {
    let t = v.trim();
    if t.len() > 10 && t.as_bytes().get(10) == Some(&b'T') && t.is_char_boundary(10) && t.is_char_boundary(11) {
        format!("{} {}", &t[..10], &t[11..])
    } else {
        t.to_string()
    }
}

fn leading_number(s: &str) -> Option<u64> {
    let digits: String = s.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn json_message(line: &str) -> Option<String> {
    json_field(line, "message").map(|v| unescape(&v))
}

fn json_field(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = line.find(&needle)? + needle.len();
    let bytes: Vec<char> = line[start..].chars().collect();
    let mut out = String::new();
    let mut escaped = false;
    for c in bytes {
        if escaped {
            out.push('\\');
            out.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '"' => return Some(out),
            other => out.push(other),
        }
    }
    None
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// 拆分 `1(Long), abc(String), null` 这种参数列表。
///
/// 值里可能带逗号（MyBatis 把字符串原样打出来），所以主分隔符是「类型后缀 + 逗号」。
/// 真正的 Java null 没有类型后缀，夹在中间时要单独认出来，否则会把后面的参数吞进去。
/// 数 SQL 里真正会被替换的 `?`：跳过引号内和转义后的。和 `substitute` 的扫描保持一致。
fn count_slots(sql: &str) -> usize {
    let mut n = 0usize;
    let mut quote_state: Option<char> = None;
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote_state {
            if c == q {
                if chars.peek() == Some(&q) {
                    chars.next();
                } else {
                    quote_state = None;
                }
            } else if c == '\\' {
                chars.next();
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote_state = Some(c),
            '?' => n += 1,
            _ => {}
        }
    }
    n
}

/// 拆分 `1(Long), abc(String), null` 这种参数列表。
///
/// MyBatis 打出来的字符串不带引号，所以 `null, hello(String)` 天然有两种读法：
/// 「NULL + 'hello'」或「'null, hello'」。`slots`（SQL 的占位符个数）是唯一能
/// 判定的依据：先按前一种切，个数不符再按后一种。
fn parse_params(payload: &str, slots: usize) -> Vec<Param> {
    let text = payload.strip_prefix(' ').unwrap_or(payload).trim_end();
    let plain = split_params(text, false);
    if slots == 0 || plain.len() == slots {
        return plain;
    }
    let merged = split_params(text, true);
    if merged.len() == slots {
        return merged;
    }
    plain
}

/// 按 `), ` 与独立 `null` 切分。`merge_quoted_null` 为真时，把开头的
/// `null, xxx(String)` 当成一个字符串值（内容里含 “null, ”）。
fn split_params(text: &str, merge_quoted_null: bool) -> Vec<Param> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        // 这一段是不是带类型后缀：`abc(String)`、`1(Long)`。
        let typed_end = rest.find("), ").map(|i| i + 1);
        if let Some(tail) = strip_null_item(rest) {
            // 判断 `null, xxx(T)` 里 xxx 的类型：段末可能是 `), `，也可能是整段结尾的 `)`。
            let segment_end = match typed_end {
                Some(end) => Some(end),
                None if rest.trim_end().ends_with(')') => Some(rest.len()),
                None => None,
            };
            let quoted_head = segment_end
                .map(|end| is_quoted_type(&split_typed(&rest[..end]).ty.to_ascii_lowercase()))
                .unwrap_or(false);
            if !(merge_quoted_null && quoted_head) {
                out.push(untyped_null());
                rest = tail;
                continue;
            }
        }
        match typed_end {
            Some(end) => {
                out.push(split_typed(&rest[..end]));
                rest = &rest[end + 2..];
            }
            None => {
                out.push(split_typed(rest));
                break;
            }
        }
    }
    out
}

/// `null, …` 开头时返回逗号后的部分。
fn strip_null_item(rest: &str) -> Option<&str> {
    if !rest.get(..4)?.eq_ignore_ascii_case("null") {
        return None;
    }
    rest.get(4..)?.strip_prefix(", ")
}

fn untyped_null() -> Param {
    Param { raw: "null".into(), ty: String::new(), rendered: String::new(), quoted: false }
}

/// 把 `abc(String)` 拆成值与类型；`null` 没有类型。
/// 值和类型之间的空白属于值本身，不 trim。
fn split_typed(chunk: &str) -> Param {
    let chunk = chunk.trim_end();
    if let Some(stripped) = chunk.strip_suffix(')') {
        if let Some(i) = stripped.rfind('(') {
            let ty = &stripped[i + 1..];
            if is_type_name(ty) {
                return Param {
                    raw: stripped[..i].to_string(),
                    ty: ty.to_string(),
                    rendered: String::new(),
                    quoted: is_quoted_type(&ty.to_ascii_lowercase()),
                };
            }
        }
    }
    Param { raw: chunk.to_string(), ty: String::new(), rendered: String::new(), quoted: false }
}

fn is_type_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$' | '[' | ']'))
}

fn is_quoted_type(ty: &str) -> bool {
    if ty.is_empty() {
        return false;
    }
    matches!(
        ty,
        "string"
            | "char"
            | "character"
            | "date"
            | "time"
            | "timestamp"
            | "datetime"
            | "localdate"
            | "localtime"
            | "localdatetime"
            | "instant"
            | "offsetdatetime"
            | "zoneddatetime"
            | "uuid"
            | "byte[]"
            | "object"
    )
}

fn is_number_type(ty: &str) -> bool {
    matches!(
        ty,
        "int"
            | "integer"
            | "long"
            | "short"
            | "byte"
            | "bigdecimal"
            | "biginteger"
            | "double"
            | "float"
            | "number"
            | "decimal"
            | "numeric"
    ) || ty.ends_with("integer")
}

fn is_bool_type(ty: &str) -> bool {
    matches!(ty, "boolean" | "bool")
}

/// 按参数类型渲染成 SQL 字面量。
///
/// MyBatis 只给真正的 null 打裸 `null`；非 null 值一律带 `(String)` 这类类型。
/// 所以「有类型」就说明这是值本身：空字符串还是 `''`，文本 `null` 还是 `'null'`。
fn render_param(p: &Param, opts: &Options) -> String {
    let ty = p.ty.to_ascii_lowercase();
    let value = p.raw.trim();

    // byte[] 打不出内容，只能留标记。
    if ty == "byte[]" || value.starts_with("[B@") {
        return format!("NULL /* unsupported byte[] {value} */");
    }
    if p.ty.is_empty() {
        // 没有类型信息：裸 null 或空值才是 NULL。
        if value.is_empty() || value.eq_ignore_ascii_case("null") {
            return opts.null_literal.clone();
        }
        // 看起来是数字就原样，否则加引号。
        if value.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '.')) {
            return value.to_string();
        }
        return quote(&p.raw, opts);
    }
    if is_bool_type(&ty) {
        return match value.to_ascii_lowercase().as_str() {
            "true" | "1" => "TRUE".into(),
            "false" | "0" => "FALSE".into(),
            _ => quote(&p.raw, opts),
        };
    }
    if is_number_type(&ty) && !p.quoted {
        // 00123(Long) 这类带前导零的值仍是数字，直接照抄；解析不了就退回加引号。
        if !value.is_empty() && value.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E')) {
            return value.to_string();
        }
        return quote(&p.raw, opts);
    }
    quote(&p.raw, opts)
}

fn quote(value: &str, opts: &Options) -> String {
    let q = opts.quote;
    let mut out = String::with_capacity(value.len() + 2);
    out.push(q);
    for c in value.chars() {
        if c == q {
            out.push(q);
        }
        out.push(c);
    }
    out.push(q);
    out
}

/// 用参数填回 `?`，跳过字符串字面量里的问号。
fn substitute(sql: &str, params: &[Param], opts: &Options, warnings: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(sql.len() + params.len() * 8);
    let mut iter = params.iter();
    let mut quote_state: Option<char> = None;
    let mut used = 0usize;
    let mut placeholders = 0usize;
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote_state {
            out.push(c);
            if c == q {
                // 处理 '' 与 "" 转义：下一个仍是同一个引号就继续待在字符串里。
                if chars.peek() == Some(&q) {
                    out.push(chars.next().unwrap());
                } else {
                    quote_state = None;
                }
            } else if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote_state = Some(c);
                out.push(c);
            }
            '?' => {
                placeholders += 1;
                match iter.next() {
                    Some(p) => {
                        used += 1;
                        let literal = render_param(p, opts);
                        if literal.starts_with("NULL /*") {
                            warnings.push(format!("第 {used} 个参数是字节数组，日志里没有可还原的内容"));
                        }
                        out.push_str(&literal);
                    }
                    None => {
                        out.push('?');
                    }
                }
            }
            other => out.push(other),
        }
    }
    if used < placeholders {
        warnings.push(format!("{} 个占位符没有参数可填，仍保留 ?", placeholders - used));
    }
    if used < params.len() {
        warnings.push(format!("参数比占位符多 {} 个，多出的没有回填", params.len() - used));
    }
    out
}

fn kind_of(sql: &str) -> Kind {
    let first = sql.trim_start().split(|c: char| c.is_whitespace() || c == '(').next().unwrap_or("");
    match first.to_ascii_uppercase().as_str() {
        "SELECT" | "SHOW" | "WITH" | "EXPLAIN" => Kind::Select,
        "INSERT" | "REPLACE" => Kind::Insert,
        "UPDATE" => Kind::Update,
        "DELETE" => Kind::Delete,
        _ => Kind::Other,
    }
}

fn build(prepared: &str, logger: &str, time: String, mut params: Vec<Param>, opts: &Options) -> Record {
    let mut warnings = Vec::new();
    // 先算好每个参数的最终写法，参数对照表要用。
    for p in params.iter_mut() {
        p.rendered = render_param(p, opts);
    }
    let restored = substitute(prepared, &params, opts, &mut warnings);
    let sql = finish(&restored, opts);
    Record {
        sql,
        prepared: prepared.trim().to_string(),
        params,
        kind: kind_of(prepared),
        rows: None,
        updates: None,
        warnings,
        logger: logger.to_string(),
        time,
    }
}

/// 美化 + 大写 + 补分号。
pub fn finish(sql: &str, opts: &Options) -> String {
    let mut text = normalize_spaces(sql.trim());
    if opts.pretty {
        text = pretty(&text);
    }
    if opts.uppercase {
        text = uppercase_keywords(&text);
    }
    let text = text.trim_end().trim_end_matches(';').trim_end().to_string();
    if opts.semicolon {
        format!("{text};")
    } else {
        text
    }
}

/// 连续空白压成一个空格，字符串字面量内部原样保留。
fn normalize_spaces(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut quote_state: Option<char> = None;
    let mut last_space = false;
    for c in sql.chars() {
        if let Some(q) = quote_state {
            out.push(c);
            if c == q {
                quote_state = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote_state = Some(c);
                last_space = false;
                out.push(c);
            }
            c if c.is_whitespace() => {
                if !last_space {
                    out.push(' ');
                    last_space = true;
                }
            }
            other => {
                last_space = false;
                out.push(other);
            }
        }
    }
    out.trim().to_string()
}

/// 在主要子句前换行，AND / OR 缩进两格；其余空格原样保留。
fn pretty(sql: &str) -> String {
    const BREAK: [&str; 12] = [
        "FROM", "WHERE", "GROUP", "ORDER", "HAVING", "LIMIT", "OFFSET", "VALUES", "SET", "UNION", "INNER", "LEFT",
    ];
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut quote_state: Option<char> = None;
    let mut i = 0;
    let mut seen_content = false;

    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote_state {
            out.push(c);
            if c == q {
                quote_state = None;
            }
            i += 1;
            continue;
        }
        if matches!(c, '\'' | '"' | '`') {
            quote_state = Some(c);
            out.push(c);
            seen_content = true;
            i += 1;
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let upper = word.to_ascii_uppercase();
            let is_break = BREAK.contains(&upper.as_str());
            let is_logic = upper == "AND" || upper == "OR";
            if (is_break || is_logic) && seen_content {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('\n');
                if is_logic {
                    out.push_str("  ");
                }
            }
            out.push_str(&word);
            seen_content = true;
            continue;
        }
        out.push(c);
        if !c.is_whitespace() {
            seen_content = true;
        }
        i += 1;
    }
    out.trim_end().to_string()
}

fn uppercase_keywords(sql: &str) -> String {
    const KEYWORDS: [&str; 48] = [
        "select", "from", "where", "and", "or", "not", "in", "is", "null", "like", "between", "order", "by", "group",
        "having", "limit", "offset", "insert", "into", "values", "update", "set", "delete", "join", "left", "right",
        "inner", "outer", "on", "as", "distinct", "count", "sum", "avg", "max", "min", "case", "when", "then", "else",
        "end", "asc", "desc", "union", "all", "exists", "true", "false",
    ];
    let mut out = String::with_capacity(sql.len());
    let mut word = String::new();
    let mut quote_state: Option<char> = None;
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote_state {
            out.push(c);
            if c == q {
                // '' 转义：连着两个引号仍在字符串里。
                if chars.peek() == Some(&q) {
                    out.push(chars.next().unwrap());
                } else {
                    quote_state = None;
                }
            }
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
            continue;
        }
        if matches!(c, '\'' | '"' | '`') {
            push_word(&mut out, &mut word, &KEYWORDS);
            quote_state = Some(c);
            out.push(c);
            continue;
        }
        push_word(&mut out, &mut word, &KEYWORDS);
        out.push(c);
    }
    push_word(&mut out, &mut word, &KEYWORDS);
    out
}

fn push_word(out: &mut String, word: &mut String, keywords: &[&str]) {
    if word.is_empty() {
        return;
    }
    if keywords.contains(&word.to_ascii_lowercase().as_str()) {
        out.push_str(&word.to_ascii_uppercase());
    } else {
        out.push_str(word);
    }
    word.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = concat!(
        "2026-12-03 12:00:00.123 DEBUG 12345 --- [nio-8080-exec-1] c.a.m.UserMapper.selectById   : ==>  Preparing: SELECT id, name FROM user WHERE id = ? AND status = ?\n",
        "2026-12-03 12:00:00.124 DEBUG 12345 --- [nio-8080-exec-1] c.a.m.UserMapper.selectById   : ==> Parameters: 123(Long), 1(Integer)\n",
        "2026-12-03 12:00:00.140 DEBUG 12345 --- [nio-8080-exec-1] c.a.m.UserMapper.selectById   : <==      Total: 1\n",
    );

    #[test]
    fn restores_one_statement() {
        let parsed = parse_log(LOG, &Options { pretty: false, ..Default::default() });
        assert_eq!(parsed.records.len(), 1);
        let r = &parsed.records[0];
        assert_eq!(r.sql, "SELECT id, name FROM user WHERE id = 123 AND status = 1");
        assert_eq!(r.rows, Some(1));
        assert_eq!(r.kind, Kind::Select);
        assert_eq!(r.logger, "c.a.m.UserMapper.selectById");
    }

    #[test]
    fn quotes_strings_and_escapes_quotes() {
        let log = concat!(
            "==>  Preparing: INSERT INTO t (a, b) VALUES (?, ?)\n",
            "==> Parameters: O'Brien(String), null\n",
        );
        let parsed = parse_log(log, &Options { pretty: false, ..Default::default() });
        assert_eq!(parsed.records[0].sql, "INSERT INTO t (a, b) VALUES ('O''Brien', NULL)");
        assert_eq!(parsed.records[0].kind, Kind::Insert);
    }

    #[test]
    fn keeps_commas_inside_values() {
        let parsed = parse_log(
            "==>  Preparing: SELECT * FROM t WHERE a IN (?, ?)\n==> Parameters: a, b(String), 2(Integer)\n",
            &Options { pretty: false, ..Default::default() },
        );
        assert_eq!(parsed.records[0].params.len(), 2);
        assert_eq!(parsed.records[0].params[0].raw, "a, b");
        assert_eq!(parsed.records[0].sql, "SELECT * FROM t WHERE a IN ('a, b', 2)");
    }

    #[test]
    fn does_not_touch_question_marks_in_literals() {
        let parsed = parse_log(
            "==>  Preparing: SELECT * FROM t WHERE a = '?' AND b = ?\n==> Parameters: 7(Integer)\n",
            &Options { pretty: false, ..Default::default() },
        );
        assert_eq!(parsed.records[0].sql, "SELECT * FROM t WHERE a = '?' AND b = 7");
    }

    #[test]
    fn reports_parameter_mismatch() {
        let parsed = parse_log(
            "==>  Preparing: SELECT * FROM t WHERE a = ? AND b = ?\n==> Parameters: 1(Integer)\n",
            &Options { pretty: false, ..Default::default() },
        );
        assert!(parsed.records[0].warnings.iter().any(|w| w.contains("占位符")), "{:?}", parsed.records[0].warnings);
    }

    #[test]
    fn parses_log4j2_json() {
        let log = r#"{"level":"DEBUG","loggerName":"c.a.m.UserMapper.list","message":"==>  Preparing: SELECT * FROM t WHERE a = ?"}
{"level":"DEBUG","loggerName":"c.a.m.UserMapper.list","message":"==> Parameters: 1(Integer)"}"#;
        let parsed = parse_log(log, &Options { pretty: false, ..Default::default() });
        assert_eq!(parsed.records.len(), 1);
        assert_eq!(parsed.records[0].sql, "SELECT * FROM t WHERE a = 1");
        assert_eq!(parsed.records[0].logger, "c.a.m.UserMapper.list");
    }

    #[test]
    fn pretty_breaks_before_clauses() {
        let parsed = parse_log(LOG, &Options::default());
        assert!(parsed.records[0].sql.contains("\nFROM "), "{}", parsed.records[0].sql);
        assert!(parsed.records[0].sql.contains("\nWHERE "), "{}", parsed.records[0].sql);
    }

    #[test]
    fn keeps_time_from_log_prefix() {
        let parsed = parse_log(LOG, &Options { pretty: false, ..Default::default() });
        assert_eq!(parsed.records[0].time, "2026-12-03 12:00:00.123");
    }

    #[test]
    fn time_survives_iso_and_json_layouts() {
        let iso = "2026-12-03T12:00:00.123+08:00 INFO [main] c.a.m.M.sel : ==>  Preparing: SELECT 1 FROM dual\n\
                   2026-12-03T12:00:00.124+08:00 INFO [main] c.a.m.M.sel : ==> Parameters: \n";
        let parsed = parse_log(iso, &Options { pretty: false, ..Default::default() });
        assert_eq!(parsed.records[0].time, "2026-12-03 12:00:00.123+08:00");

        let json = r#"{"@timestamp":"2026-12-03T04:00:00.500Z","loggerName":"c.a.m.U.list","message":"==>  Preparing: SELECT * FROM t WHERE a = ?"}
{"@timestamp":"2026-12-03T04:00:00.501Z","loggerName":"c.a.m.U.list","message":"==> Parameters: 1(Integer)"}"#;
        let parsed = parse_log(json, &Options { pretty: false, ..Default::default() });
        assert_eq!(parsed.records[0].time, "2026-12-03 04:00:00.500Z");
    }

    #[test]
    fn time_is_empty_when_log_has_none() {
        let parsed = parse_log(
            "==>  Preparing: SELECT 1\n==> Parameters: \n",
            &Options { pretty: false, ..Default::default() },
        );
        assert_eq!(parsed.records[0].time, "");
    }

    #[test]
    fn semicolon_and_null_style_follow_options() {
        let opts = Options { semicolon: true, null_literal: "null".into(), pretty: false, ..Default::default() };
        let parsed = parse_log("==>  Preparing: UPDATE t SET a = ?\n==> Parameters: null\n", &opts);
        assert_eq!(parsed.records[0].sql, "UPDATE t SET a = null;");
    }

    #[test]
    fn orphan_preparing_is_counted() {
        let parsed = parse_log("==>  Preparing: SELECT * FROM t WHERE a = ?\n", &Options::default());
        assert!(parsed.records.is_empty());
        assert_eq!(parsed.orphan_sql, 1);
        assert!(parsed.hint.unwrap().contains("Parameters"));
    }

    #[test]
    fn boolean_and_dates_are_renderable() {
        let parsed = parse_log(
            "==>  Preparing: INSERT INTO t VALUES (?, ?)\n==> Parameters: true(Boolean), 2026-12-03 12:00:00.0(Timestamp)\n",
            &Options { pretty: false, ..Default::default() },
        );
        assert_eq!(parsed.records[0].sql, "INSERT INTO t VALUES (TRUE, '2026-12-03 12:00:00.0')");
    }

    #[test]
    fn typed_empty_string_and_text_null_are_values() {
        // MyBatis 只给真正的 null 打裸 null；带 (String) 的是值本身。
        let parsed = parse_log(
            "==>  Preparing: INSERT INTO t VALUES (?, ?, ?)\n==> Parameters: (String), null(String), null\n",
            &Options { pretty: false, ..Default::default() },
        );
        let r = &parsed.records[0];
        assert_eq!(r.sql, "INSERT INTO t VALUES ('', 'null', NULL)");
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    }

    #[test]
    fn pairs_statements_from_different_threads() {
        let log = concat!(
            "2026-12-03 12:00:00.100 DEBUG 1 --- [exec-1] c.a.m.UserMapper.byId  : ==>  Preparing: SELECT * FROM users WHERE id = ?\n",
            "2026-12-03 12:00:00.101 DEBUG 1 --- [exec-2] c.a.m.OrderMapper.byId : ==>  Preparing: SELECT * FROM orders WHERE id = ?\n",
            "2026-12-03 12:00:00.102 DEBUG 1 --- [exec-1] c.a.m.UserMapper.byId  : ==> Parameters: 101(Long)\n",
            "2026-12-03 12:00:00.103 DEBUG 1 --- [exec-2] c.a.m.OrderMapper.byId : ==> Parameters: 202(Long)\n",
        );
        let parsed = parse_log(log, &Options { pretty: false, ..Default::default() });
        assert_eq!(parsed.records.len(), 2);
        assert_eq!(parsed.records[0].sql, "SELECT * FROM users WHERE id = 101");
        assert_eq!(parsed.records[1].sql, "SELECT * FROM orders WHERE id = 202");
        assert_eq!(parsed.orphan_sql, 0);
    }

    #[test]
    fn incremental_reads_keep_pending_statement() {
        let opts = Options { pretty: false, ..Default::default() };
        let mut parser = Parser::new();
        let first = parser.feed("==>  Preparing: SELECT * FROM users WHERE id = ?\n", &opts);
        assert!(first.records.is_empty(), "只有 Preparing 时不该产出记录");
        let second = parser.feed("==> Parameters: 101(Long)\n", &opts);
        assert_eq!(second.records.len(), 1);
        assert_eq!(second.records[0].sql, "SELECT * FROM users WHERE id = 101");
    }

    #[test]
    fn incremental_reads_keep_partial_line() {
        let opts = Options { pretty: false, ..Default::default() };
        let mut parser = Parser::new();
        let first = parser.feed("==>  Preparing: SELECT * FROM t WHERE a = ?\n==> Param", &opts);
        assert!(first.records.is_empty());
        let second = parser.feed("eters: 7(Integer)\n", &opts);
        assert_eq!(second.records.len(), 1);
        assert_eq!(second.records[0].sql, "SELECT * FROM t WHERE a = 7");
    }

    #[test]
    fn splits_untyped_null_before_other_params() {
        let parsed = parse_log(
            "==>  Preparing: INSERT INTO t VALUES (?, ?)\n==> Parameters: null, 7(Integer)\n",
            &Options { pretty: false, ..Default::default() },
        );
        assert_eq!(parsed.records[0].params.len(), 2);
        assert_eq!(parsed.records[0].sql, "INSERT INTO t VALUES (NULL, 7)");
    }

    /// 线程已明确且不同时，即使只剩一条待配对也不能把参数拼上去。
    #[test]
    fn rejects_parameters_from_unknown_thread() {
        let log = concat!(
            "2026-12-03 12:00:00.100 DEBUG 1 --- [exec-1] c.a.UserMapper.byId  : ==>  Preparing: SELECT * FROM users WHERE id = ?\n",
            "2026-12-03 12:00:00.101 DEBUG 1 --- [exec-2] c.a.OrderMapper.byId : ==> Parameters: 202(Long)\n",
            "2026-12-03 12:00:00.102 DEBUG 1 --- [exec-1] c.a.UserMapper.byId  : ==> Parameters: 101(Long)\n",
        );
        let parsed = parse_log(log, &Options { pretty: false, ..Default::default() });
        assert_eq!(parsed.records.len(), 1, "exec-2 的参数不该配给 exec-1");
        assert_eq!(parsed.records[0].sql, "SELECT * FROM users WHERE id = 101");
        assert_eq!(parsed.orphan_sql, 1);
    }

    /// 三个占位符、中间夹一个 String：`null` 是独立项。
    #[test]
    fn splits_null_before_typed_string_when_slots_match() {
        let parsed = parse_log(
            "==>  Preparing: INSERT INTO t VALUES (?, ?, ?)\n==> Parameters: null, hello(String), 7(Integer)\n",
            &Options { pretty: false, ..Default::default() },
        );
        let r = &parsed.records[0];
        assert_eq!(r.params.len(), 3);
        assert_eq!(r.sql, "INSERT INTO t VALUES (NULL, 'hello', 7)");
        assert!(r.warnings.is_empty(), "warnings: {:?}", r.warnings);
    }

    /// 两个占位符、第二参数是无类型文本：`null` 仍是独立项。
    #[test]
    fn splits_null_before_untyped_text_when_two_slots() {
        let parsed = parse_log(
            "==>  Preparing: INSERT INTO t VALUES (?, ?)\n==> Parameters: null, hello\n",
            &Options { pretty: false, ..Default::default() },
        );
        let r = &parsed.records[0];
        assert_eq!(r.params.len(), 2);
        assert_eq!(r.sql, "INSERT INTO t VALUES (NULL, 'hello')");
    }

    /// 只有一个占位符时，`null, hello(String)` 是一个内容含 “null, ” 的字符串。
    #[test]
    fn merges_null_into_string_when_one_slot() {
        let parsed = parse_log(
            "==>  Preparing: INSERT INTO t VALUES (?)\n==> Parameters: null, hello(String)\n",
            &Options { pretty: false, ..Default::default() },
        );
        let r = &parsed.records[0];
        assert_eq!(r.params.len(), 1);
        assert_eq!(r.sql, "INSERT INTO t VALUES ('null, hello')");
    }
}
