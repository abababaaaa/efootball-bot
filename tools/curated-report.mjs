// 从离线推理结果生成对照表。分组和文件名只用于评估。
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { join } from "node:path";

const root = fileURLToPath(new URL("../dataset_work/", import.meta.url));
function read(name) {
  const [header, ...lines] = readFileSync(join(root,name), "utf8").trimEnd().split(/\r?\n/);
  const keys = header.replace(/^\uFEFF/, "").split("\t");
  for (const key of ["file", "screen", "cold_screen"]) {
    if (!keys.includes(key)) throw Error(name + " 缺少 " + key);
  }
  const rows = new Map();
  for (const line of lines) {
    const fields = line.split("\t");
    const row = Object.fromEntries(keys.map((key, i) => [key, fields[i]]));
    if (keys.length !== fields.length || rows.has(row.file)) throw Error("无效记录 " + row.file);
    rows.set(row.file, row);
  }
  if (rows.size !== 1085) throw Error("图库不完整 " + name);
  return rows;
}
const before = read("curated-before-cold.tsv");
const previous = read("curated-before-finish.tsv");
const current = read("curated-replay.tsv");
const groups = {};
const changes = [], review = [];
const summary = { total: current.size, groups, historySensitive: [0,0,0],
  coldUnknown: [0,0,0], dynamicCandidates: 0, protectedFrames: 0, protectedConflicts: 0 };
for (const [file,row] of current) {
  const rows = [before.get(file), previous.get(file), row];
  if (rows.some(r => !r)) throw Error("基线缺少文件 " + file);
  const id = file.split("_")[1];
  const g = groups[id] ??= { total:0, coldMatch:[0,0,0], warmMatch:[0,0,0], candidate:0 };
  g.total++;
  rows.forEach((r,i) => {
    g.coldMatch[i] += Number(r.cold_screen === "InMatch");
    g.warmMatch[i] += Number(r.screen === "InMatch");
    summary.historySensitive[i] += Number(r.cold_screen !== r.screen);
    summary.coldUnknown[i] += Number(r.cold_screen === "Unknown");
  });
  if (row.candidate === "true") { g.candidate++; summary.dynamicCandidates++; }
  if (["02","03","04","05","07","09"].includes(id)) {
    summary.protectedFrames++;
    if (row.screen === "InMatch" || row.cold_screen === "InMatch" || row.candidate === "true")
      summary.protectedConflicts++;
  }
  if (rows.some(r => r.cold_screen !== row.cold_screen || r.screen !== row.screen)
      || row.candidate === "true") {
    changes.push([file, ...rows.map(r=>r.cold_screen), ...rows.map(r=>r.screen),
      row.candidate, row.cold_evidence, row.evidence]);
  }
  if (row.cold_screen === "Unknown" || row.cold_screen !== row.screen) {
    review.push([row.candidate === "true" ? "需连续画面" :
      row.cold_screen !== row.screen ? "历史差异" : "未知页",file,row.cold_screen,row.screen,row.cold_evidence]);
  }
}
function table(file, header, rows) {
  writeFileSync(join(root,file), "\uFEFF" + [header,...rows].map(r=>r.join("\t")).join("\r\n")+"\r\n");
}
table("cold-diff.tsv", ["图片","原始冷启动","上版冷启动","当前冷启动","原始有历史","上版有历史","当前有历史","需连续复核","冷启动判据","有历史判据"],changes);
table("curated-review.tsv",["待复核原因","文件","冷启动","有比赛历史","冷启动判据"],review);
summary.order = ["最初版本","本轮改造前","本轮改造后"];
writeFileSync(join(root,"cold-summary.json"),JSON.stringify(summary,null,2)+"\n");
console.log(JSON.stringify({...summary,groups:groups["01"]}));
if (summary.protectedConflicts) process.exitCode = 1;
