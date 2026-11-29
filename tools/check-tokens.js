// 检查样式表是否"主题不写死"：
// 令牌层与主题层可以有颜色字面量；组件层（标记之后）一个都不许有。
// 用法：node tools/check-tokens.js

const fs = require("fs");
const path = require("path");

const file = path.join(__dirname, "..", "apps", "desktop", "web", "styles.css");
const css = fs.readFileSync(file, "utf8");

const MARKER = "组件层：只用令牌";
const idx = css.indexOf(MARKER);
if (idx < 0) {
  console.error(`找不到「${MARKER}」标记，无法区分令牌层与组件层`);
  process.exit(1);
}

const componentLayer = css.slice(idx);
const lines = componentLayer.split(/\r?\n/);

const patterns = [
  { name: "hex", re: /#[0-9a-fA-F]{3,8}\b/g },
  { name: "rgb", re: /\brgba?\(/g },
  { name: "hsl", re: /\bhsla?\(/g },
];

let bad = 0;
lines.forEach((line, i) => {
  const code = line.replace(/\/\*.*?\*\//g, "");
  for (const p of patterns) {
    const m = code.match(p.re);
    if (!m) continue;
    // color-mix() 里的 var() 是允许的，这里只拦字面量
    console.log(`${p.name}: ${m.join(", ")}  →  ${line.trim()}`);
    bad += 1;
  }
});

if (bad) {
  console.error(`\n组件层发现 ${bad} 处颜色字面量。请改为引用 var(--token)，并在主题块里定义。`);
  process.exit(1);
}

// 主题数量统计（只数选择器行，避免把注释里的示例算进去）
const themeCount = (css.match(/^\[data-theme="[a-z0-9]+"\]\s*\{/gm) || []).length;
const typeNames = new Set((css.match(/--t-[a-z]+:/g) || []).map((s) => s.slice(0, -1)));
console.log(
  `OK：组件层无颜色字面量；主题 ${themeCount} 套；类型令牌 ${typeNames.size} 个（各主题按需覆盖）。`
);
