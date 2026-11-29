# 主题与文件类型

两条硬规则：

1. **组件层不写任何颜色字面量**，只引用 `var(--token)`。这一条由 [`tools/check-tokens.js`](../tools/check-tokens.js) 强制检查，不靠自觉。
2. **文件类型只决定"分类 + 三字缩写"，颜色由主题令牌决定**。加一个扩展名不需要碰 CSS。

## 1. 三层结构

```
tokens (:root)        尺寸、字体、类型色基线
   ↓
themes ([data-theme])  每套主题覆盖一组语义令牌
   ↓
components             只用 var()，零字面量
```

`<html data-theme="night">` 切换主题，DOM 与组件不重建，只换变量。

## 2. 令牌清单

| 组 | 令牌 | 用途 |
|---|---|---|
| 表面 | `--bg` `--panel` `--panel-2` `--panel-3` | 窗口底、面板、悬停、徽标底 |
| 描边 | `--line` `--line-soft` | 分隔线、行内细线 |
| 文字 | `--fg` `--fg-dim` `--fg-faint` | 正文、次要、辅助 |
| 强调 | `--accent` `--accent-soft` `--accent-line` `--shadow` | 焦点、选中、焦点环 |
| 选中 | `--sel-bg` `--sel-fg` `--sel-dim` | 选中行背景、主文字、次要文字 |
| 状态 | `--danger` | 错误 |
| 滚动条 | `--scroll` `--scroll-hover` | |
| 类型 | `--t-dir` `--t-code` `--t-config` `--t-doc` `--t-data` `--t-image` `--t-video` `--t-audio` `--t-model` `--t-archive` `--t-font` `--t-exe` `--t-other` | 13 类文件徽标 |

尺寸令牌：`--row-h`（行高，密度）、`--radius`、`--mono`、`--sans`。

徽标的底色与描边不是写死的，而是从类型色派生：

```css
.ico {
  color: var(--tint);
  background: color-mix(in srgb, var(--tint) var(--ico-bg), transparent);
  border: 1px solid color-mix(in srgb, var(--tint) var(--ico-border), transparent);
}
```

每个主题只需给一个类型色，透明度比例由 `--ico-bg` / `--ico-border` 统一控制，浅色主题把比例调低即可。

## 3. 现有主题

| id | 名称 | 定位 |
|---|---|---|
| `night` | 夜航 | 默认，深冷色 + 蓝强调 |
| `slate` | 暖石 | 深中性 + 琥珀强调，长时间阅读不刺眼 |
| `paper` | 纸白 | 浅色，白天/打印预览 |
| `nord` | 北境 | Nord 色系，低饱和 |

切换方式：

- 左下角四个色点，点击即换；
- `Ctrl+Shift+1..4`；
- URL：`http://127.0.0.1:1420/#theme=paper&split`；
- 选择记在 `localStorage`（`ae.theme`），下次启动恢复。

## 4. 新增一套主题（三步，不动组件）

1. 在 `styles.css` 里加一个块：

```css
[data-theme="mytheme"] {
  --bg: #...;      /* 必须给全部语义令牌，缺一个就会回落到 :root 的深色值 */
  --panel: #...;
  /* ... */
  --t-code: #...;  /* 类型色按需覆盖，不覆盖则用默认 */
}
```

2. 在 `app.js` 的 `THEMES` 里加一条：

```js
{ id: "mytheme", name: "我的主题", dot: "#..." }
```

3. 刷新。左下角自动多一个色点，`check-tokens` 仍应通过。

## 5. 文件类型

分类只有 13 个，缩写 ≤ 3 字符（徽标 20×16，7.5px 等宽字体）：

| 分类 | 令牌 | 典型扩展名 |
|---|---|---|
| code | `--t-code` | rs py js ts tsx cpp c h glsl css html vue lua ps1 sh |
| config | `--t-config` | json toml yaml ini env conf lock |
| doc | `--t-doc` | md txt pdf docx log |
| data | `--t-data` | csv tsv xlsx sqlite db sql parquet |
| image | `--t-image` | png jpg webp exr hdr tga psd svg dds |
| video | `--t-video` | mp4 mkv mov avi webm mxf |
| audio | `--t-audio` | wav mp3 flac ogg aac |
| model | `--t-model` | glb gltf obj fbx stl blend usd abc ply vdb |
| archive | `--t-archive` | zip rar 7z tar gz xz zst |
| font | `--t-font` | ttf otf woff woff2 |
| exe | `--t-exe` | exe dll msi sys so dylib bin iso |
| dir | `--t-dir` | 文件夹（用 CSS 画的文件夹轮廓，不是文字） |
| other | `--t-other` | 其余；未知扩展名取前 3 字母大写，无扩展名只显示空徽标 |

维护方式：只在 `app.js` 的 `EXT_TYPES` 表里加一行 `扩展名: ["分类", "缩写"]`。

## 6. 已知限制

- 对比度只做了人工检查，**没有逐项跑 WCAG 计算**；`paper` 主题下浅色类型色已改成深色版本，但没实测小字号下的可读性。
- 徽标宽度固定 20px，四字母缩写（如 `WEBM`）会被截成 `WEB`；规则是缩写 ≤ 3 字符。
- 类型色目前不区分"同名不同类"（例如 `.ts` 既可能是 TypeScript 也可能是视频传输流），按代码处理。
