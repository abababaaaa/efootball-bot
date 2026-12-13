// node tools/navigation-evidence.mjs dist/logs > navigation.json
// 旧日志的相邻动作和新日志的首次回读分开统计，均不代表因果关系。
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const root = process.argv[2] ?? "dist/logs";
const files = readdirSync(root).filter(name => /^bot-.*\.yml$/.test(name));
const pages = new Map(), transitions = new Map(), observed = new Map();
let total = 0;
for (const file of files) {
  let previous;
  for (const line of readFileSync(join(root, file), "utf8").split(/\r?\n/)) {
    if (/会话启动|会话已停止|重启游戏|引擎退出|接力「/.test(line)) previous = null;
    const readback = line.match(/\[导航回读\] 「([^」]+)」 (.+?) → 「([^」]+)」 (?:[^\d\n]+ )?(\d+)ms/);
    if (readback) {
      const [, from, input, to, delay] = readback;
      const action = input.replace(/^🎮/, "");
      const key = JSON.stringify([from, action, to]);
      const row = observed.get(key) ?? { from, action, to, count: 0, totalMs: 0 };
      row.count++;
      row.totalMs += Number(delay);
      observed.set(key, row);
      continue;
    }
    const hit = line.match(/time: "([^"]+)".*画面「([^」]+)」.*动作：([^"]+)/);
    if (!hit) continue;
    const [, stamp, page, raw] = hit;
    const time = Date.parse(stamp);
    const action = raw.startsWith("🎮") ? raw.slice(2) : raw.includes("点击") ? "点击" : "其他";
    if (previous && time >= previous.time && time - previous.time <= 10000) {
      const key = JSON.stringify([previous.page, previous.action, page]);
      transitions.set(key, (transitions.get(key) ?? 0) + 1);
    }
    previous = { page, action, time };
    pages.set(page, (pages.get(page) ?? 0) + 1);
    total++;
  }
}
const rows = [...transitions].map(([k, count]) => {
  const [from, action, to] = JSON.parse(k);
  return { from, action, to, count };
}).sort((a, b) => b.count - a.count);
const readbacks = [...observed.values()].sort((a, b) => b.count - a.count);
console.log(JSON.stringify({ files: files.length, total, pages: Object.fromEntries(pages), rows, readbacks }, null, 2));
