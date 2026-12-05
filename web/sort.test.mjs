// 结果列表排序比较器的回归测试。跑法：node --test web/sort.test.mjs
//
// 面板脚本内嵌在 index.html 里，这里把 timeKey / sortRecords 两个函数抽出来单独测，
// 重点覆盖「时间戳带不同时区偏移」的情况 —— 按字符串比会排错先后。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const here = dirname(fileURLToPath(import.meta.url));
const html = readFileSync(join(here, "index.html"), "utf8");
const script = html.match(/<script>([\s\S]*?)<\/script>/)[1];

function extractSource(name) {
  return script.match(new RegExp(`function ${name}\\([\\s\\S]*?\\n  \\}`))[0];
}

// 两个函数要放在同一个作用域里编译：sortRecords 内部会调用 timeKey。
const { timeKey, sortRecords } = new Function(
  `${extractSource("timeKey")}\n${extractSource("sortRecords")}\n return { timeKey, sortRecords };`,
)();

const rec = (time, sql) => ({ time, sql });
const order = (list) => list.map((r) => r.sql).join(",");

test("带时区偏移的时间按真实时刻比较", () => {
  // 10:00+08:00 是 02:00Z，比 03:00Z 早一小时；字符串比较会把它排在前面。
  const list = [rec("2026-12-03 10:00:00.000+08:00", "A"), rec("2026-12-03 03:00:00.000Z", "B")];
  assert.equal(order(sortRecords(list, "desc")), "B,A");
  assert.ok(timeKey("2026-12-03 10:00:00.000+08:00") < timeKey("2026-12-03 03:00:00.000Z"));
});

test("负偏移同样按时刻比较", () => {
  // 06:00-05:00 是 11:00Z，早于 12:00Z。
  const list = [rec("2026-12-03 06:00:00-05:00", "A"), rec("2026-12-03 12:00:00Z", "B")];
  assert.equal(order(sortRecords(list, "desc")), "B,A");
});

test("跨时区跨日不错序", () => {
  // 23:30+08:00 是 15:30Z，早于 16:00Z。
  const list = [rec("2026-12-03 23:30:00+08:00", "A"), rec("2026-12-03 16:00:00Z", "B")];
  assert.equal(order(sortRecords(list, "desc")), "B,A");
});

test("无时区的定长格式仍按时间倒序", () => {
  const list = [
    rec("2026-12-03 15:41:02.318", "A"),
    rec("2026-12-03 15:41:05.001", "B"),
    rec("2026-12-03 15:41:03.900", "C"),
  ];
  assert.equal(order(sortRecords(list, "desc")), "B,C,A");
});

test("同一时刻的两种写法按追加顺序倒排", () => {
  const list = [rec("2026-12-03 10:00:00.000+08:00", "A"), rec("2026-12-03 02:00:00.000Z", "B")];
  assert.equal(order(sortRecords(list, "desc")), "B,A");
});

test("只有时分秒、没有日期的记录排在有日期的后面", () => {
  const list = [rec("15:41:02.318", "A"), rec("2026-12-03 01:00:00.000Z", "B")];
  assert.equal(order(sortRecords(list, "desc")), "B,A");
  assert.equal(timeKey("15:41:02.318"), null);
});

test("T 分隔与逗号小数秒", () => {
  const list = [rec("2026-12-03T12:00:00,500", "A"), rec("2026-12-03T12:00:00,700", "B")];
  assert.equal(order(sortRecords(list, "desc")), "B,A");
});

test("无法解析的时间按追加顺序倒排，排在可比较的后面", () => {
  const list = [rec("not-a-time", "A"), rec("2026-12-03 01:00:00.000Z", "B"), rec("", "C")];
  assert.equal(order(sortRecords(list, "desc")), "B,C,A");
});

test("全部不可比较时按解析先后倒排", () => {
  const list = [rec("15:41:02.318", "A"), rec("15:41:05.001", "B"), rec("15:41:03.900", "C")];
  assert.equal(order(sortRecords(list, "desc")), "C,B,A");
});

test("正序保持日志原顺序，单条不受影响", () => {
  const list = [rec("2026-12-03 15:41:05.001", "B"), rec("2026-12-03 15:41:02.318", "A")];
  assert.equal(order(sortRecords(list, "asc")), "B,A");
  assert.equal(sortRecords([rec("2026-12-03 15:41:02.318", "A")], "desc").length, 1);
});
