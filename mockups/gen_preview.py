import io, json, os, re, sys

ROOT = r"E:\openidea_plugins\MyBatisLogRestorer"
SRC = os.path.join(ROOT, "web", "index.html")
OUT = os.path.join(ROOT, "out")

import time
NOW = int(time.time())
RECS = [
    {
        "kind": "SELECT",
        "sql": "SELECT id, title, city, show_time\nFROM t_concert\nWHERE artist_id = 1024\n  AND show_time > '2026-12-01 00:00:00'\nORDER BY show_time ASC\nLIMIT 20",
        "prepared": "SELECT id, title, city, show_time FROM t_concert WHERE artist_id = ? AND show_time > ? ORDER BY show_time ASC LIMIT 20",
        "logger": "c.d.mapper.ConcertMapper.selectUpcoming",
        "time": "15:52:07.418",
        "rows": 12,
        "updates": None,
        "warnings": [],
        "params": [{"raw": "1024", "ty": "Long", "rendered": "1024"}],
    },
    {
        "kind": "INSERT",
        "sql": "INSERT INTO t_order (id, user_id, amount)\nVALUES (88012, 1024, 680.00)",
        "prepared": "INSERT INTO t_order (id, user_id, amount) VALUES (?, ?, ?)",
        "logger": "c.d.mapper.OrderMapper.insert",
        "time": "15:52:09.031",
        "rows": 1,
        "updates": None,
        "warnings": [],
        "params": [
            {"raw": "88012", "ty": "Long", "rendered": "88012"},
            {"raw": "1024", "ty": "Long", "rendered": "1024"},
            {"raw": "680.00", "ty": "BigDecimal", "rendered": "680.00"},
        ],
    },
]

CAND3 = [
    {"path": "logs/app.log", "readAs": "logs/app.log", "size": 2202009, "modified": NOW - 180, "hasSql": True, "origin": "配置"},
    {"path": "logs/sql.log", "readAs": "logs/sql.log", "size": 86016, "modified": NOW - 740, "hasSql": True, "origin": "约定"},
    {"path": "target/logs/app.log", "readAs": "target/logs/app.log", "size": 1258291, "modified": NOW - 90000, "hasSql": False, "origin": "扫描"},
]

CAND4 = CAND3 + [
    {"path": "logs/app.log.2026-12-02.0.gz", "readAs": "logs/app.log.2026-12-02.0.gz",
     "size": 3565158, "modified": NOW - 90000, "hasSql": False, "origin": "扫描"},
]

CHECKS_BAD = [
    {"label": "logback / application 里没有指定日志文件", "ok": False},
    {"label": "logs/、target/logs/ 下没有日志文件", "ok": False},
    {"label": "项目里没有 .log 文件（被 gitignore 的扫不到）", "ok": False},
]

MOCK = r"""
<script>
(function () {
  var mode = (new URLSearchParams(location.search)).get("s") || "one";
  var RECS = __RECS__;
  var CAND3 = __CAND3__;
  var CAND4 = CAND3.concat([{ "path": "logs/app.log.2026-12-02.0.gz",
    "readAs": "logs/app.log.2026-12-02.0.gz", "size": 3565158,
    "modified": CAND3[2].modified, "hasSql": false, "origin": "扫描" }]);
  var CHECKS_BAD = __CHECKS__;
  var cb = null;

  function send(obj) { if (cb) { cb(JSON.stringify(obj)); } }

  function report(cands, checks) {
    return { candidates: cands, checks: checks, hasProject: true };
  }

  window.openidea = {
    postMessage: function (raw) {
      var m = {};
      try { m = JSON.parse(raw); } catch (e) { return; }
      if (m.op === "ready") {
        send({ op: "state", version: "0.8.0", config: { quote: "'", nullLiteral: "NULL",
          uppercase: false, pretty: true, semicolon: false },
          records: [], orphanSql: 0, manualRecords: [], manualOrphan: 0,
          manualSource: "", hint: null, source: "", input: "", history: [],
          watching: false, auto: false, autoDetect: true, picked: "", declined: "",
          report: null, path: "" });
        if (mode === "probing") { return; }   // 停在骨架
        setTimeout(function () {
          if (mode === "one") {
            send({ op: "watching", path: "logs/app.log", auto: true, records: RECS, added: 2 });
            send({ op: "detected", auto: true, watching: true, path: "logs/app.log",
              autoDetect: true,
              report: report([CAND3[0]], [
                { label: "配置里指到了 1 个日志路径", ok: true },
                { label: "常见路径下找到了日志文件", ok: true },
                { label: "项目里扫到了 .log 文件", ok: true }]) });
          } else if (mode === "multi") {
            send({ op: "watching", path: "logs/app.log", auto: true, records: RECS, added: 2 });
            send({ op: "detected", auto: true, watching: true, path: "logs/app.log",
              autoDetect: true,
              report: report(CAND4, [
                { label: "配置里指到了 1 个日志路径", ok: true },
                { label: "常见路径下找到了日志文件", ok: true },
                { label: "项目里扫到了 .log 文件", ok: true }]) });
          } else if (mode === "cands") {
            send({ op: "detected", auto: false, watching: false, path: "", autoDetect: true,
              report: report(CAND3, [
                { label: "配置里指到了 1 个日志路径", ok: true },
                { label: "常见路径下找到了日志文件", ok: true },
                { label: "项目里扫到了 .log 文件", ok: true }]) });
          } else if (mode === "diag") {
            send({ op: "detected", auto: false, watching: false, path: "", autoDetect: true,
              report: report([], CHECKS_BAD) });
          } else if (mode === "nosql") {
            send({ op: "watching", path: "logs/app.log", auto: true, records: [], added: 0 });
            send({ op: "detected", auto: true, watching: true, path: "logs/app.log",
              autoDetect: true, report: report([CAND3[0]], [
                { label: "配置里指到了 1 个日志路径", ok: true },
                { label: "常见路径下找到了日志文件", ok: true },
                { label: "项目里扫到了 .log 文件", ok: true }]) });
          } else if (mode === "halted") {
            // 停掉之后：旧记录还在，状态条留路径，两个按钮都可点。
            send({ op: "detected", auto: true, watching: true, path: "logs/app.log",
              autoDetect: true, report: report(CAND4, [
                { label: "配置里指到了 1 个日志路径", ok: true },
                { label: "常见路径下找到了日志文件", ok: true },
                { label: "项目里扫到了 .log 文件", ok: true }]) });
            send({ op: "watching", path: "logs/app.log", auto: true, records: RECS, added: 2 });
            setTimeout(function () {
              send({ op: "stopped", path: "logs/app.log", declined: "logs/app.log" });
            }, 260);
          } else if (mode === "stopped") {
            send({ op: "detected", auto: false, watching: false, path: "", autoDetect: true,
              report: report([CAND3[0]], [
                { label: "配置里指到了 1 个日志路径", ok: true },
                { label: "常见路径下找到了日志文件", ok: true },
                { label: "项目里扫到了 .log 文件", ok: true }]) });
            send({ op: "stopped", declined: "logs/app.log" });
          }
        }, 320);
        return;
      }
      if (m.op === "attach") {
        send({ op: "watching", path: m.path, auto: false, records: RECS, added: 2 });
      }
      if (m.op === "watch") {
        // 真实后端会续听上一次的文件；这里同样回一条 watching。
        send({ op: "watching", path: "logs/app.log", auto: false, records: RECS, added: 2 });
      }
      if (m.op === "redetect") {
        send({ op: "detected", auto: false, watching: false, path: "", autoDetect: true,
          report: report([], CHECKS_BAD) });
      }
    },
    onMessage: function (fn) { cb = fn; }
  };

  var q = new URLSearchParams(location.search);
  if (q.get("sw")) {
    setTimeout(function () { var b = document.getElementById("btn-swap"); if (b) { b.click(); } }, 900);
  }
  if (q.get("tab")) {
    setTimeout(function () {
      var t = document.querySelector('.tab[data-tab="' + q.get("tab") + '"]');
      if (t) { t.click(); }
    }, 1600);
  }
  if (q.get("row")) {
    setTimeout(function () {
      var rows = document.querySelectorAll(".sw-row");
      var r = rows[Number(q.get("row")) - 1];
      if (r) { r.click(); }
    }, 1500);
  }

  setTimeout(function () {
    document.body.setAttribute("data-vw", String(window.innerWidth));
    document.body.setAttribute("data-lb", String(document.querySelector(".livebar").getBoundingClientRect().width));
    document.body.setAttribute("data-rd", String(document.getElementById("btn-redetect").getBoundingClientRect().left));
  }, 600);
})();
</script>
<style>
  html, body { background: #1e1f22 !important; }
  .card { animation: none !important; }
  .sk i { animation: none !important; opacity: .6; }
</style>
"""


def main():
    src = io.open(SRC, encoding="utf-8").read()
    stub = (MOCK.replace("__RECS__", json.dumps(RECS, ensure_ascii=False))
                .replace("__CAND3__", json.dumps(CAND3, ensure_ascii=False))
                .replace("__CHECKS__", json.dumps(CHECKS_BAD, ensure_ascii=False)))
    anchor = '<div class="toast" id="toast"></div>'
    if anchor not in src:
        sys.exit("anchor not found")
    out = src.replace(anchor, anchor + stub, 1)
    os.makedirs(OUT, exist_ok=True)
    for mode in ["probing", "one", "multi", "cands", "diag", "nosql", "halted", "stopped"]:
        path = os.path.join(OUT, "preview-05-%s.html" % mode)
        io.open(path, "w", encoding="utf-8").write(out)
        print("wrote", path)


main()
