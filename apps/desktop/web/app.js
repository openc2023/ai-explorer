/* AI Explorer —— 无构建步骤的前端。
 * 直接用原生 ES + DOM：当前环境的沙箱禁止子进程管道，vite/esbuild 起不来，
 * 所以这一版不引入打包器。等环境允许再换 React + Vite，行为契约不变。
 */
(() => {
  "use strict";

  function showFatal(message) {
    const el = document.getElementById("toast");
    if (el) {
      el.textContent = `启动失败：${message}`;
      el.classList.remove("hidden");
    }
    console.error(message);
  }

  window.addEventListener("error", (e) => showFatal(e.message));
  window.addEventListener("unhandledrejection", (e) => {
    const reason = e.reason;
    showFatal(reason && reason.message ? reason.message : String(reason));
  });

  const ROW_H = 26;
  const PAGE = 500;
  /** 单个目录最多驻留多少条（内存上限，超出就停止追加）。 */
  const MAX_LOADED = 100_000;
  /** 最多缓存多少个目录的条目，避免开一堆标签后内存无限涨。 */
  const MAX_PANES = 12;
  let renderEpoch = 0;

  // ---------------- IPC ----------------

  const internals = window.__TAURI_INTERNALS__;
  const isDesktop = Boolean(internals && internals.invoke);
  const invoke = isDesktop ? (cmd, args) => internals.invoke(cmd, args) : null;

  const MOCK_PATHS = {
    "C:\\Users\\USER": [
      ["Desktop", "dir"],
      ["Downloads", "dir"],
      ["Documents", "dir"],
      ["Pictures", "dir"],
      ["esp32", "dir"],
      ["studio", "dir"],
      ["notes.md", "file", 1200],
      ["todo.txt", "file", 320],
    ],
    "C:\\Users": [
      ["USER", "dir"],
      ["Public", "dir"],
      ["Default", "dir"],
      ["desktop.ini", "file", 282],
    ],
    "C:\\Users\\USER\\Downloads": [
      ["esp32", "dir"],
      ["ai-explorer", "dir"],
      ["deskscope", "dir"],
      ["releases", "dir"],
      ["radar_mouse_3d_prototype.zip", "file", 162614703],
      ["scene_final.blend", "file", 18874368],
      ["chair_hero.glb", "file", 5242880],
      ["beauty_v3.exr", "file", 41943040],
      ["render_preview.mp4", "file", 25165824],
      ["PROJECT_HANDOFF.md", "file", 3451],
      ["package.json", "file", 1024],
      ["main.rs", "file", 8192],
    ],
    "C:\\Users\\USER\\Downloads\\esp32": [
      ["ai-explorer", "dir"],
      ["deskscope", "dir"],
      ["esp32_test_lab", "dir"],
      ["firmware-analysis", "dir"],
      ["tools", "dir"],
      ["firmware.bin", "file", 1310720],
      ["platformio.ini", "file", 512],
      ["main.cpp", "file", 6144],
      ["AGENTS.md", "file", 3179],
      ["README.md", "file", 1045],
    ],
  };

  const MOCK_FALLBACK = [
    ["renders", "dir"],
    ["textures", "dir"],
    ["scripts", "dir"],
    ["beauty_v1.exr", "file", 24117248],
    ["beauty_v2.exr", "file", 26214400],
    ["normal_4k.png", "file", 8388608],
    ["roughness.png", "file", 4194304],
    ["scene.blend", "file", 12582912],
    ["chair.glb", "file", 3670016],
    ["tyre.stl", "file", 1048576],
    ["clip_01.mp4", "file", 52428800],
    ["ambient.wav", "file", 10485760],
    ["SFPro.woff2", "file", 262144],
    ["anim.abc", "file", 18874368],
    ["export.zip", "file", 73400320],
    ["config.toml", "file", 2048],
    ["notes.md", "file", 812],
    ["data.csv", "file", 65536],
    ["build.ps1", "file", 4096],
    ["main.rs", "file", 6144],
    ["app.py", "file", 3072],
    ["shader.glsl", "file", 1536],
    ["icon.svg", "file", 2048],
  ];

  const MOCK_PREVIEW = `# AI Explorer

多列视图（Miller Columns）已接入。

- Ctrl+M　切换 列表 / 多列视图
- Ctrl+\\　双栏
- Ctrl+T / Ctrl+W　新建 / 关闭标签页
- F7　新建文件夹
- F2　重命名　Delete　删除
- Ctrl+C / Ctrl+V　内部剪贴板
- 空格　快速预览（本面板）

> 文本预览最多读取 64KB，且按 UTF-8 字符边界截断；
> 含 NUL 字节的文件会被判为二进制，不做文本渲染。
`;

  function mockList(path, opts) {    const base = MOCK_PATHS[path] || MOCK_FALLBACK;
    const rows = base
      .map(([name, kind, size]) => ({
        name,
        kind,
        size: kind === "file" ? size : null,
        mtimeMs: Date.now() - name.length * 3_600_000,
        hidden: false,
        readonly: false,
      }))
      .filter((e) => e.kind === "dir" || e.name !== "ai-explorer" || path !== "C:\\Users\\USER\\Downloads");

    const key = opts.sortKey || "name";
    const dir = opts.sortDesc ? -1 : 1;
    rows.sort((a, b) => {
      if (a.kind !== b.kind) return a.kind === "dir" ? -1 : 1;
      if (key === "size") return ((a.size || 0) - (b.size || 0)) * dir;
      if (key === "mtime") return ((a.mtimeMs || 0) - (b.mtimeMs || 0)) * dir;
      return a.name.localeCompare(b.name, undefined, { numeric: true }) * dir;
    });

    const offset = opts.cursor ? Number(opts.cursor) : 0;
    const limit = opts.limit || PAGE;
    return {
      entries: rows.slice(offset, offset + limit),
      next: offset + limit < rows.length ? String(offset + limit) : null,
      total: rows.length,
      truncated: false,
    };
  }

  async function apiList(path, opts = {}) {
    if (!isDesktop) {
      await new Promise((r) => setTimeout(r, 60));
      return mockList(path, opts);
    }
    return invoke("list_dir", {
      path,
      cursor: opts.cursor ?? null,
      limit: opts.limit ?? PAGE,
      sortKey: opts.sortKey ?? "name",
      sortDesc: Boolean(opts.sortDesc),
    });
  }

  async function apiPlaces() {
    if (!isDesktop) {
      return [
        { name: "主目录", path: "C:\\Users\\USER", kind: "home" },
        { name: "下载", path: "C:\\Users\\USER\\Downloads", kind: "folder" },
        { name: "桌面", path: "C:\\Users\\USER\\Desktop", kind: "folder" },
        { name: "C:", path: "C:\\", kind: "drive" },
      ];
    }
    return invoke("places");
  }

  async function apiNewFolder(dir) {
    if (!isDesktop) {
      await new Promise((r) => setTimeout(r, 40));
      return `新建文件夹 ${Date.now() % 1000}`;
    }
    return invoke("new_folder", { dir });
  }

  async function apiCopy(src, dstDir, conflict = "rename") {
    if (!isDesktop) {
      await new Promise((r) => setTimeout(r, 60));
      return `${src} (copy)`;
    }
    return invoke("copy_path", { src, dstDir, conflict });
  }

  async function apiMove(src, dstDir, conflict = "rename") {
    if (!isDesktop) {
      await new Promise((r) => setTimeout(r, 40));
      return `${dstDir}\\${src.split(/[\\/]/).pop()}`;
    }
    return invoke("move_path", { src, dstDir, conflict });
  }

  async function apiDelete(path, permanent = false) {
    if (!isDesktop) {
      await new Promise((r) => setTimeout(r, 40));
      return { kind: permanent ? "permanent" : "recycle", id: null, note: null };
    }
    return invoke("delete_path", { path, permanent });
  }

  async function apiRestore(kind, id, path) {
    if (!isDesktop) return path;
    return invoke("restore_path", { kind, id, path });
  }

  async function apiStamp(path) {
    if (!isDesktop) return null;
    return invoke("dir_stamp", { path });
  }

  async function apiTransferStart(src, dstDir) {
    if (!isDesktop) throw new Error("浏览器预览模式没有真实传输");
    return invoke("transfer_start", {
      src,
      dstDir,
      conflict: "rename",
      verify: false,
      priority: "interactive",
    });
  }

  async function apiTransferMove(src, dstDir) {
    if (!isDesktop) throw new Error("浏览器预览模式没有真实移动");
    return invoke("transfer_move", { src, dstDir, verify: false });
  }

  async function apiTransferList() {
    if (!isDesktop) return [];
    return invoke("transfer_list");
  }

  async function apiTransferCmd(command, id) {
    if (!isDesktop) return;
    return invoke(command, { id });
  }

  async function apiClipboardRead() {
    if (!isDesktop) return [];
    return invoke("clipboard_read_files");
  }

  async function apiClipboardWrite(paths) {
    if (!isDesktop) return;
    return invoke("clipboard_write_files", { paths });
  }

  async function apiPaste(paths, dstDir, mode, policy) {
    if (!isDesktop) throw new Error("浏览器预览模式没有真实粘贴");
    return invoke("paste_paths", { paths, dstDir, mode, policy });
  }

  async function apiDragStart(paths) {
    if (!isDesktop) return;
    return invoke("drag_start", { paths });
  }

  async function apiRename(path, newName) {
    if (!isDesktop) {
      await new Promise((r) => setTimeout(r, 40));
      return path.replace(/[^\\/]+$/, newName);
    }
    return invoke("rename_path", { path, newName });
  }

  async function apiPreview(path) {
    if (!isDesktop) {
      await new Promise((r) => setTimeout(r, 90));
      return { text: MOCK_PREVIEW, truncated: false, isBinary: false };
    }
    return invoke("read_preview", { path });
  }

  function mockImageUrl() {
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="480" height="300">
      <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
        <stop offset="0" stop-color="#4c8dff"/><stop offset="1" stop-color="#8b5cf6"/>
      </linearGradient></defs>
      <rect width="480" height="300" fill="#0b0d10"/>
      <rect x="24" y="24" width="432" height="252" rx="10" fill="url(#g)" opacity="0.9"/>
      <text x="240" y="158" font-family="monospace" font-size="22" fill="#fff"
        text-anchor="middle">IMAGE PREVIEW</text>
    </svg>`;
    return `data:image/svg+xml;utf8,${encodeURIComponent(svg)}`;
  }

  async function apiImageDataUrl(path) {
    if (!isDesktop) {
      await new Promise((r) => setTimeout(r, 80));
      return mockImageUrl();
    }
    return invoke("read_image_data_url", { path });
  }

  // ---------------- 工具 ----------------

  const $ = (sel, root = document) => root.querySelector(sel);

  function fmtSize(n) {
    if (n == null) return "";
    const units = ["B", "KB", "MB", "GB", "TB"];
    let v = n;
    let i = 0;
    while (v >= 1024 && i < units.length - 1) {
      v /= 1024;
      i += 1;
    }
    return `${i === 0 ? v : v.toFixed(v < 10 ? 1 : 0)} ${units[i]}`;
  }

  function fmtTime(ms) {
    if (!ms) return "";
    const d = new Date(ms);
    const p = (x) => String(x).padStart(2, "0");
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
  }

  function joinPath(dir, name) {
    return /[\\/]$/.test(dir) ? dir + name : `${dir}\\${name}`;
  }

  function parentOf(path) {
    const norm = path.replace(/[\\/]+$/, "");
    if (/^[A-Za-z]:$/.test(norm)) return `${norm}\\`;
    const i = Math.max(norm.lastIndexOf("\\"), norm.lastIndexOf("/"));
    if (i <= 0) return "\\";
    const head = norm.slice(0, i);
    return /^[A-Za-z]:$/.test(head) ? `${head}\\` : head;
  }

  function crumbsFor(path) {
    const parts = path.replace(/\//g, "\\").split("\\").filter(Boolean);
    if (!parts.length) return [{ label: "\\", path: "\\" }];
    const out = [];
    let acc = `${parts[0]}\\`;
    out.push({ label: parts[0], path: acc });
    for (let i = 1; i < parts.length; i += 1) {
      acc = `${acc.replace(/\\$/, "")}\\${parts[i]}`;
      out.push({ label: parts[i], path: acc });
    }
    return out;
  }

  const tabName = (path) => {
    const parts = path.replace(/[\\/]+$/, "").split(/[\\/]/);
    return parts[parts.length - 1] || path;
  };

  // ---------------- 主题 ----------------

  const THEMES = [
    { id: "night", name: "夜航", dot: "#4c8dff" },
    { id: "slate", name: "暖石", dot: "#e0a458" },
    { id: "paper", name: "纸白", dot: "#2f6feb" },
    { id: "nord", name: "北境", dot: "#88c0d0" },
  ];

  const THEME_KEY = "ae.theme";
  const VIEW_KEY = "ae.view";
  const SESSION_KEY = "ae.session";

  /** 保存当前工作空间（标签、分栏、视图、排序不需要存，重开时按默认）。 */
  function saveSession() {
    try {
      const data = {
        tabIndex: state.tabIndex,
        tabs: state.tabs.map((t) => ({ left: t.left, right: t.right, active: t.active })),
        view: state.view,
        showHidden: state.showHidden,
      };
      localStorage.setItem(SESSION_KEY, JSON.stringify(data));
    } catch {
      /* 隐私模式忽略 */
    }
  }

  function loadSession() {
    try {
      const raw = localStorage.getItem(SESSION_KEY);
      if (!raw) return null;
      const data = JSON.parse(raw);
      if (!data || !Array.isArray(data.tabs) || data.tabs.length === 0) return null;
      const tabs = data.tabs
        .filter((t) => t && typeof t.left === "string" && t.left)
        .slice(0, 20)
        .map((t) => ({
          id: crypto.randomUUID(),
          left: t.left,
          right: typeof t.right === "string" && t.right ? t.right : null,
          active: t.active === "right" && t.right ? "right" : "left",
        }));
      if (!tabs.length) return null;
      const index = Math.min(Math.max(0, Number(data.tabIndex) || 0), tabs.length - 1);
      return { tabs, tabIndex: index };
    } catch {
      return null;
    }
  }

  function currentTheme() {
    return document.documentElement.dataset.theme || "night";
  }

  function applyTheme(id) {
    const t = THEMES.find((x) => x.id === id) || THEMES[0];
    document.documentElement.dataset.theme = t.id;
    try {
      localStorage.setItem(THEME_KEY, t.id);
    } catch {
      /* 隐私模式忽略 */
    }
    renderThemes();
  }

  function renderThemes() {
    const box = $("#themes");
    if (!box) return;
    box.innerHTML = "";
    THEMES.forEach((t, i) => {
      const b = document.createElement("button");
      b.className = "theme-dot" + (t.id === currentTheme() ? " active" : "");
      b.style.setProperty("--dot", t.dot);
      b.title = `主题：${t.name}（Ctrl+Shift+${i + 1}）`;
      b.addEventListener("click", () => applyTheme(t.id));
      box.appendChild(b);
    });
    const label = document.createElement("span");
    label.className = "theme-name";
    label.textContent = (THEMES.find((x) => x.id === currentTheme()) || THEMES[0]).name;
    box.appendChild(label);
  }

  // ---------------- 文件类型 ----------------
  // 颜色只在 CSS 令牌里定义（--t-*），这里只负责"分类 + 三字缩写"。

  const EXT_TYPES = {
    rs: ["code", "RS"], py: ["code", "PY"], js: ["code", "JS"], mjs: ["code", "MJS"],
    ts: ["code", "TS"], tsx: ["code", "TSX"], jsx: ["code", "JSX"],
    c: ["code", "C"], h: ["code", "H"], cpp: ["code", "C++"], cc: ["code", "C++"],
    hpp: ["code", "H++"], cs: ["code", "C#"], go: ["code", "GO"], java: ["code", "JV"],
    kt: ["code", "KT"], swift: ["code", "SW"], lua: ["code", "LUA"],
    sh: ["code", "SH"], bash: ["code", "SH"], ps1: ["code", "PS1"], bat: ["code", "BAT"],
    glsl: ["code", "GLSL"], hlsl: ["code", "HLSL"], wgsl: ["code", "WGSL"], metal: ["code", "MTL"],
    css: ["code", "CSS"], scss: ["code", "SCSS"], html: ["code", "HTML"], htm: ["code", "HTML"],
    vue: ["code", "VUE"], svelte: ["code", "SV"], php: ["code", "PHP"], rb: ["code", "RB"],

    json: ["config", "JSON"], jsonc: ["config", "JSON"], toml: ["config", "TOML"],
    yaml: ["config", "YML"], yml: ["config", "YML"], ini: ["config", "INI"],
    env: ["config", "ENV"], conf: ["config", "CONF"], lock: ["config", "LOCK"],

    md: ["doc", "MD"], txt: ["doc", "TXT"], pdf: ["doc", "PDF"], doc: ["doc", "DOC"],
    docx: ["doc", "DOC"], rtf: ["doc", "RTF"], log: ["doc", "LOG"],

    csv: ["data", "CSV"], tsv: ["data", "TSV"], xlsx: ["data", "XLS"], xls: ["data", "XLS"],
    parquet: ["data", "PQ"], db: ["data", "DB"], sqlite: ["data", "DB"], sql: ["data", "SQL"],

    png: ["image", "PNG"], jpg: ["image", "JPG"], jpeg: ["image", "JPG"], webp: ["image", "WEBP"],
    gif: ["image", "GIF"], bmp: ["image", "BMP"], tif: ["image", "TIF"], tiff: ["image", "TIF"],
    psd: ["image", "PSD"], exr: ["image", "EXR"], hdr: ["image", "HDR"], tga: ["image", "TGA"],
    dds: ["image", "DDS"], svg: ["image", "SVG"], ico: ["image", "ICO"], ai: ["image", "AI"],

    mp4: ["video", "MP4"], mkv: ["video", "MKV"], mov: ["video", "MOV"], avi: ["video", "AVI"],
    webm: ["video", "WEBM"], mxf: ["video", "MXF"],

    wav: ["audio", "WAV"], mp3: ["audio", "MP3"], flac: ["audio", "FLAC"], ogg: ["audio", "OGG"],
    aac: ["audio", "AAC"],

    glb: ["model", "GLB"], gltf: ["model", "GLT"], obj: ["model", "OBJ"], fbx: ["model", "FBX"],
    stl: ["model", "STL"], blend: ["model", "BLD"], blend1: ["model", "BAK"], usd: ["model", "USD"],
    usdz: ["model", "USDZ"], abc: ["model", "ABC"], ply: ["model", "PLY"], vdb: ["model", "VDB"],

    zip: ["archive", "ZIP"], rar: ["archive", "RAR"], "7z": ["archive", "7Z"], tar: ["archive", "TAR"],
    gz: ["archive", "GZ"], xz: ["archive", "XZ"], zst: ["archive", "ZST"],

    ttf: ["font", "TTF"], otf: ["font", "OTF"], woff: ["font", "WOFF"], woff2: ["font", "W2"],

    exe: ["exe", "EXE"], dll: ["exe", "DLL"], msi: ["exe", "MSI"], sys: ["exe", "SYS"],
    so: ["exe", "SO"], dylib: ["exe", "DYLIB"], bin: ["exe", "BIN"], iso: ["exe", "ISO"],
  };

  function extOf(name) {
    const i = name.lastIndexOf(".");
    return i > 0 && i < name.length - 1 ? name.slice(i + 1).toLowerCase() : "";
  }

  function typeOf(entry) {
    if (entry.kind === "dir") return { cat: "dir", abbr: "" };
    const ext = extOf(entry.name);
    const hit = EXT_TYPES[ext];
    if (hit) return { cat: hit[0], abbr: hit[1] };
    if (!ext) return { cat: "other", abbr: "" };
    return { cat: "other", abbr: ext.slice(0, 3).toUpperCase() };
  }

  function makeIcon(entry) {
    const { cat, abbr } = typeOf(entry);
    const ico = document.createElement("span");
    ico.className = cat === "dir" ? "ico dir" : "ico";
    ico.title = cat === "dir" ? "文件夹" : abbr || "文件";
    if (cat !== "dir") {
      ico.style.setProperty("--tint", `var(--t-${cat})`);
      ico.textContent = abbr;
    }
    return ico;
  }

  // ---------------- 状态 ----------------

  const panes = new Map();
  const state = {
    places: [],
    tabs: [],
    tabIndex: 0,
    view: "list",
    showHidden: false,
  };

  function currentTab() {
    return state.tabs[state.tabIndex];
  }

  function activePath() {
    const tab = currentTab();
    return tab.active === "right" && tab.right ? tab.right : tab.left;
  }

  function setActivePath(path) {
    const tab = currentTab();
    if (tab.active === "right" && tab.right) tab.right = path;
    else tab.left = path;
  }

  function getPane(path) {
    let p = panes.get(path);
    if (!p) {
      p = {
        path,
        entries: [],
        total: null,
        cursor: null,
        done: false,
        pumping: false,
        truncated: false,
        error: null,
        selected: -1,
        sortKey: "name",
        sortDesc: false,
        scrollTop: 0,
        epoch: 0,
        lastUsed: Date.now(),
        el: null,
        listEl: null,
        rowsEl: null,
        spacerEl: null,
        footEl: null,
        views: new Set(),
        primaryListEl: null,
        autoSelect: false,
      };
      panes.set(path, p);
    }
    p.lastUsed = Date.now();
    return p;
  }

  /** 只保留最近用过的若干目录，避免多标签/多列把内存吃满。 */
  function prunePanes() {
    if (panes.size <= MAX_PANES) return;
    const stale = [...panes.entries()]
      .filter(([, p]) => p.epoch !== renderEpoch)
      .sort((a, b) => (a[1].lastUsed || 0) - (b[1].lastUsed || 0));

    for (const [path] of stale) {
      if (panes.size <= MAX_PANES) break;
      panes.delete(path);
    }
  }

  // ---------------- 渲染：侧栏 / 标签 ----------------

  function renderSidebar() {
    const box = $("#places");
    box.innerHTML = "";
    const cur = activePath();
    for (const place of state.places) {
      const el = document.createElement("div");
      el.className = "place" + (place.path === cur ? " active" : "");
      el.title = place.path;
      const glyph = document.createElement("span");
      glyph.className = "place-glyph";
      glyph.textContent = place.kind === "drive" ? "▤" : place.kind === "home" ? "⌂" : "▸";
      const name = document.createElement("span");
      name.textContent = place.name;
      el.append(glyph, name);
      el.addEventListener("click", () => navigate(place.path));
      box.appendChild(el);
    }
  }

  function renderTabs() {
    const bar = $("#tabbar");
    bar.innerHTML = "";
    state.tabs.forEach((tab, i) => {
      const el = document.createElement("div");
      el.className = "tab" + (i === state.tabIndex ? " active" : "");
      el.title = tab.left;
      const name = document.createElement("span");
      name.className = "tab-name";
      const activePathInTab = tab.active === "right" && tab.right ? tab.right : tab.left;
      name.textContent = tabName(activePathInTab);
      el.title = activePathInTab;
      el.appendChild(name);

      const close = document.createElement("button");
      close.className = "tab-close";
      close.textContent = "×";
      close.title = "关闭标签页 (Ctrl+W)";
      close.addEventListener("click", (e) => {
        e.stopPropagation();
        closeTab(i);
      });
      el.appendChild(close);

      el.addEventListener("click", () => {
        state.tabIndex = i;
        renderAll();
      });
      bar.appendChild(el);
    });

    const add = document.createElement("button");
    add.className = "tab-add";
    add.textContent = "+";
    add.title = "新标签页 (Ctrl+T)";
    add.addEventListener("click", () => newTab(activePath()));
    bar.appendChild(add);
  }

  // ---------------- 渲染：面板 ----------------

  function buildPane(path, side) {
    const p = getPane(path);
    p.epoch = renderEpoch;
    const frag = $("#pane-tpl").content.cloneNode(true);
    const root = frag.querySelector(".pane");
    root.dataset.side = side;
    root.classList.toggle("focused", currentTab().active === side || !currentTab().right);

    const crumbs = root.querySelector(".crumbs");
    for (const [i, c] of crumbsFor(path).entries()) {
      if (i > 0) {
        const sep = document.createElement("span");
        sep.className = "sep";
        sep.textContent = "›";
        crumbs.appendChild(sep);
      }
      const b = document.createElement("button");
      b.className = "crumb";
      b.textContent = c.label;
      b.title = c.path;
      b.addEventListener("click", () => navigate(c.path));
      crumbs.appendChild(b);
    }

    attachPathEditor(root.querySelector(".pane-head"), p);

    const colhead = root.querySelector(".colhead");
    colhead.addEventListener("click", (e) => {
      const btn = e.target.closest("[data-sort]");
      if (!btn) return;
      const key = btn.dataset.sort;
      if (p.sortKey === key) {
        p.sortDesc = !p.sortDesc;
      } else {
        p.sortKey = key;
        p.sortDesc = false;
      }
      updateColhead(p, root);
      reloadPane(p);
    });
    updateColhead(p, root);

    root.querySelector('[data-act="up"]').addEventListener("click", () => navigate(parentOf(p.path)));
    root.querySelector('[data-act="reload"]').addEventListener("click", () => reloadPane(p));
    root.querySelector('[data-act="newfolder"]').addEventListener("click", () => newFolder(p));
    root.querySelector(".pane-actions").appendChild(makeViewButton());

    const list = root.querySelector(".list");
    const rows = root.querySelector(".rows");
    const spacer = root.querySelector(".spacer");
    const foot = root.querySelector(".pane-foot");

    const els = { listEl: list, rowsEl: rows, spacerEl: spacer };
    p.el = root;
    p.listEl = list;
    p.rowsEl = rows;
    p.spacerEl = spacer;
    p.footEl = foot;
    p.viewEls = els;
    p.primaryListEl = list;
    p.views.clear();
    p.views.add(() => {
      renderRowsIn(p, els);
      renderFootIn(p, foot);
    });

    list.addEventListener("scroll", () => {
      p.scrollTop = list.scrollTop;
      renderRowsIn(p, els);
    });

    list.addEventListener("click", (e) => {
      const row = e.target.closest(".row");
      if (!row) return;
      selectIndex(p, Number(row.dataset.index));
      focusPane(side);
    });

    list.addEventListener("dblclick", (e) => {
      const row = e.target.closest(".row");
      if (!row) return;
      openEntry(p, p.entries[Number(row.dataset.index)]);
    });

    root.addEventListener("mousedown", () => focusPane(side));

    return { root, p };
  }

  function focusPane(side) {
    const tab = currentTab();
    if (tab.active === side) return;
    if (side === "right" && !tab.right) return;
    tab.active = side;
    // 只切类名，不重建 DOM——否则 mousedown 之后的重建会把随后的 click 目标丢掉。
    for (const el of document.querySelectorAll(".pane")) {
      el.classList.toggle("focused", el.dataset.side === side);
    }
    renderSidebar();
    renderStatus();
  }

  function renderPanes() {
    const container = $("#panes");
    const tab = currentTab();
    renderEpoch += 1;
    container.classList.toggle("split", Boolean(tab.right));
    container.innerHTML = "";

    const sides = tab.right ? ["left", "right"] : ["left"];
    for (const side of sides) {
      const path = side === "right" ? tab.right : tab.left;
      const { root, p } = state.view === "miller" ? buildMiller(side) : buildPane(path, side);
      container.appendChild(root);
      if (p.primaryListEl) p.primaryListEl.scrollTop = p.scrollTop;
      if (!p.entries.length && !p.pumping && !p.done && !p.error) pump(p);
      notify(p);
    }

    prunePanes();
  }

  // ---------------- 可编辑地址栏（Ctrl+L / 双击面包屑） ----------------

  function attachPathEditor(head, p) {
    const input = document.createElement("input");
    input.className = "path-input hidden";
    input.spellcheck = false;
    head.appendChild(input);

    const close = () => input.classList.add("hidden");
    const open = () => {
      input.value = p.path;
      input.classList.remove("hidden");
      input.focus();
      input.select();
    };

    input.addEventListener("keydown", (e) => {
      e.stopPropagation();
      if (e.key === "Enter") {
        const value = input.value.trim();
        close();
        if (value) navigate(value);
      } else if (e.key === "Escape") {
        close();
      }
    });
    input.addEventListener("blur", close);
    head.addEventListener("dblclick", (e) => {
      if (e.target.closest(".crumbs")) open();
    });

    p.openPathEditor = open;
  }

  // ---------------- 多列（Miller Columns） ----------------

  function makeViewButton() {
    const b = document.createElement("button");
    b.className = "btn";
    b.textContent = state.view === "miller" ? "≣" : "▥";
    b.title = state.view === "miller" ? "切换到列表视图 (Ctrl+M)" : "切换到多列视图 (Ctrl+M)";
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      toggleView();
    });
    return b;
  }

  function toggleView() {
    state.view = state.view === "miller" ? "list" : "miller";
    try {
      localStorage.setItem(VIEW_KEY, state.view);
    } catch {
      /* 隐私模式忽略 */
    }
    renderAll();
  }

  /** 从盘符到当前目录的祖先链，Miller 的每一列就是其中一项。 */
  function millerChain(path) {
    const parts = path.replace(/\//g, "\\").split("\\").filter(Boolean);
    if (!parts.length) return ["\\"];
    const chain = [`${parts[0]}\\`];
    let acc = chain[0];
    for (let i = 1; i < parts.length; i += 1) {
      acc = `${acc.replace(/\\$/, "")}\\${parts[i]}`;
      chain.push(acc);
    }
    return chain;
  }

  function buildMillerHead(path, side, p) {
    const head = document.createElement("div");
    head.className = "pane-head";

    const crumbs = document.createElement("div");
    crumbs.className = "crumbs";
    for (const [i, c] of crumbsFor(path).entries()) {
      if (i > 0) {
        const sep = document.createElement("span");
        sep.className = "sep";
        sep.textContent = "›";
        crumbs.appendChild(sep);
      }
      const b = document.createElement("button");
      b.className = "crumb";
      b.textContent = c.label;
      b.title = c.path;
      b.addEventListener("click", () => navigate(c.path));
      crumbs.appendChild(b);
    }
    head.appendChild(crumbs);

    const actions = document.createElement("div");
    actions.className = "pane-actions";
    const mk = (label, title, fn) => {
      const b = document.createElement("button");
      b.className = "btn";
      b.textContent = label;
      b.title = title;
      b.addEventListener("click", (e) => {
        e.stopPropagation();
        fn();
      });
      return b;
    };
    actions.append(
      mk("↑", "上一级 (Backspace)", () => navigate(parentOf(path))),
      mk("⟳", "刷新 (F5)", () => reloadPane(p)),
      mk("＋", "新建文件夹 (F7)", () => newFolder(p)),
      makeViewButton()
    );
    head.appendChild(actions);
    attachPathEditor(head, p);
    return head;
  }

  function buildColumn(path, side) {
    const p = getPane(path);
    p.epoch = renderEpoch;
    const col = document.createElement("div");
    col.className = "mcol";
    col.dataset.path = path;

    const head = document.createElement("div");
    head.className = "mcol-head";
    const label = path.replace(/\\$/, "").split("\\").pop() || path;
    head.textContent = label;
    head.title = path;
    col.appendChild(head);

    const list = document.createElement("div");
    list.className = "list";
    const spacer = document.createElement("div");
    spacer.className = "spacer";
    const rows = document.createElement("div");
    rows.className = "rows";
    spacer.appendChild(rows);
    list.appendChild(spacer);
    col.appendChild(list);

    const els = { listEl: list, rowsEl: rows, spacerEl: spacer };
    p.primaryListEl = list;
    p.views.clear();
    p.views.add(() => renderRowsIn(p, els));

    list.scrollTop = p.scrollTop;
    list.addEventListener("scroll", () => {
      p.scrollTop = list.scrollTop;
      renderRowsIn(p, els);
    });

    list.addEventListener("click", (e) => {
      const row = e.target.closest(".row");
      if (!row) return;
      const idx = Number(row.dataset.index);
      const entry = p.entries[idx];
      p.selected = idx;
      focusPane(side);
      if (entry && entry.kind === "dir") {
        navigate(joinPath(path, entry.name));
      } else {
        notify(p);
        ensureVisible(p);
      }
    });

    renderRowsIn(p, els);
    if (!p.entries.length && !p.pumping && !p.done && !p.error) pump(p);
    return col;
  }

  function buildMiller(side) {
    const tab = currentTab();
    const path = side === "right" ? tab.right : tab.left;
    const p = getPane(path);

    const root = document.createElement("section");
    root.className = "pane miller-pane";
    root.dataset.side = side;
    root.classList.toggle("focused", tab.active === side || !tab.right);

    root.appendChild(buildMillerHead(path, side, p));

    const scroller = document.createElement("div");
    scroller.className = "miller";
    for (const colPath of millerChain(path)) {
      scroller.appendChild(buildColumn(colPath, side));
    }
    root.appendChild(scroller);
    root.addEventListener("mousedown", () => focusPane(side));

    requestAnimationFrame(() => {
      scroller.scrollLeft = scroller.scrollWidth;
    });

    return { root, p };
  }

  function updateColhead(p, root) {
    const head = root.querySelector(".colhead");
    if (!head) return;
    for (const btn of head.querySelectorAll("[data-sort]")) {
      const active = btn.dataset.sort === p.sortKey;
      btn.classList.toggle("active", active);
      btn.textContent = btn.dataset.label + (active ? (p.sortDesc ? " ▼" : " ▲") : "");
    }
  }

  function renderRows(p) {
    if (p.viewEls) renderRowsIn(p, p.viewEls);
  }

  /** 把某个目录的数据渲染进指定的一组元素（列表视图 / 多列视图的某一列共用）。 */
  function renderRowsIn(p, els) {
    const { listEl, rowsEl, spacerEl } = els;
    if (!listEl) return;
    const total = p.entries.length;
    spacerEl.style.height = `${total * ROW_H}px`;

    if (total === 0) {
      rowsEl.style.transform = "translateY(0)";
      const msg = p.error
        ? ""
        : p.pumping
          ? "<b>读取中…</b>"
          : "<b>空文件夹</b><span>F7 新建文件夹，F5 刷新</span>";
      rowsEl.innerHTML = msg ? `<div class="empty">${msg}</div>` : "";
      return;
    }

    const viewH = listEl.clientHeight || 400;
    const start = Math.max(0, Math.floor(listEl.scrollTop / ROW_H) - 4);
    const end = Math.min(total, start + Math.ceil(viewH / ROW_H) + 8);

    rowsEl.style.transform = `translateY(${start * ROW_H}px)`;
    rowsEl.innerHTML = "";
    const frag = document.createDocumentFragment();
    for (let i = start; i < end; i += 1) frag.appendChild(makeRow(p, p.entries[i], i));
    rowsEl.appendChild(frag);

    // 滚到接近已载入末尾时继续加载下一页。
    maybeLoadMore(p, end, total);
  }

  /** 数据变化后通知所有已注册的视图刷新。 */
  function notify(p) {
    for (const view of p.views) view();
    renderStatus();
  }

  function makeRow(p, entry, index) {
    const row = document.createElement("div");
    row.className =
      "row" +
      (index === p.selected ? " selected" : "") +
      (entry.hidden ? " hidden-entry" : "");
    row.dataset.index = String(index);

    if (isDesktop) {
      // 交给原生 OLE 拖拽：WebView 自己的 HTML5 拖拽会与 Explorer 不兼容。
      row.draggable = true;
      row.addEventListener("dragstart", (ev) => {
        ev.preventDefault();
        apiDragStart([joinPath(p.path, entry.name)]).catch((err) => {
          flash(`发起拖拽失败：${err && err.message ? err.message : err}`);
        });
      });
    }

    const ico = makeIcon(entry);

    const name = document.createElement("span");
    name.className = "name";
    name.textContent = entry.name;
    name.title = entry.name;

    const mtime = document.createElement("span");
    mtime.className = "mtime";
    mtime.textContent = fmtTime(entry.mtimeMs);

    const size = document.createElement("span");
    size.className = "size";
    size.textContent = entry.kind === "dir" ? "" : fmtSize(entry.size);

    row.append(ico, name, mtime, size);
    return row;
  }

  function renderFoot(p) {
    if (p.footEl) renderFootIn(p, p.footEl);
  }

  function renderFootIn(p, footEl) {
    if (!footEl) return;
    let html = "";
    if (p.error) {
      html = `<span class="err">${escapeHtml(p.error)}</span><button class="retry">重试</button>`;
    } else if (p.pumping) {
      html = `读取中… ${p.entries.length}/${p.total ?? "?"}`;
    } else if (p.truncated) {
      html = `目录过大：仅载入前 ${p.entries.length} 项（上限保护）`;
    } else if (!p.done && p.entries.length === 0) {
      html = "空目录";
    } else if (!p.done) {
      html = `已载入 ${p.entries.length}${p.total != null ? ` / ${p.total}` : ""} · 滚动继续加载`;
    }
    footEl.innerHTML = html;
    const retry = footEl.querySelector(".retry");
    if (retry) retry.addEventListener("click", () => reloadPane(p));
  }

  function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
  }

  function renderStatus() {
    const bar = $("#statusbar");
    const p = getPane(activePath());
    const sel = p.selected >= 0 ? p.entries[p.selected] : null;
    const clip = clipboard.path
      ? `<span class="seg muted">剪贴板 ${escapeHtml(clipboard.path.split(/[\\/]/).pop() || "")}</span>`
      : "";
    bar.innerHTML = `
      <span class="seg">${p.total == null ? "—" : p.total} 项</span>
      <span class="seg muted">${sel ? escapeHtml(sel.name) : "未选择"}</span>
      <span class="spacer"></span>
      ${clip}
      <span class="seg mode">${state.view === "miller" ? "MILLER" : "LIST"}</span>
      ${currentTab().right ? '<span class="seg mode">SPLIT</span>' : ""}
      <span class="seg">${isDesktop ? "本地" : "预览"}</span>
    `;
  }

  function renderAll() {
    renderSidebar();
    renderTabs();
    renderPanes();
    renderStatus();
    saveSession();
  }

  // ---------------- 数据加载 ----------------

  /** 只取一页；滚动到底再取下一页（真正的分批加载，首屏不被大目录拖住）。 */
  async function pump(p) {
    if (p.pumping || p.done || p.error) return;
    if (p.entries.length >= MAX_LOADED) {
      p.truncated = true;
      p.done = true;
      notify(p);
      return;
    }

    p.pumping = true;
    notify(p);
    const seq = p.loadSeq || 0;
    try {
      const page = await apiList(p.path, {
        cursor: p.cursor,
        limit: PAGE,
        sortKey: p.sortKey,
        sortDesc: p.sortDesc,
      });
      // 快速切换目录/刷新后，迟到的旧结果必须丢弃，不能覆盖当前目录。
      if (seq !== (p.loadSeq || 0)) {
        p.pumping = false;
        return;
      }
      p.entries.push(...page.entries.filter((e) => state.showHidden || !e.hidden));
      p.total = page.total ?? p.entries.length;
      p.truncated = Boolean(page.truncated) || p.entries.length >= MAX_LOADED;
      p.cursor = page.next;
      p.done = page.next == null || p.truncated;
    } catch (err) {
      p.error = String(err && err.message ? err.message : err);
    }
    p.pumping = false;

    // 刷新后尽量保住原来的选中项（按名字匹配）。
    if (p.reselectName) {
      const idx = p.entries.findIndex((e) => e.name === p.reselectName);
      p.reselectName = null;
      if (idx >= 0) p.selected = idx;
    }
    // 多列视图里进入新目录时，自动选中第一项（与资源管理器一致）
    if (p.autoSelect && p.selected < 0 && p.entries.length) {
      p.selected = 0;
      p.autoSelect = false;
    }
    notify(p);
  }

  /** 视口接近已载入末尾时继续取下一页。 */
  function maybeLoadMore(p, end, total) {
    if (p.done || p.pumping || p.error) return;
    if (total === 0) return;
    if (end >= total - 8) pump(p);
  }

  function reloadPane(p, keepSelection = true) {
    p.loadSeq = (p.loadSeq || 0) + 1;
    if (keepSelection && p.selected >= 0) {
      p.reselectName = p.entries[p.selected] ? p.entries[p.selected].name : null;
    }
    p.entries = [];
    p.total = null;
    p.cursor = null;
    p.done = false;
    p.error = null;
    p.truncated = false;
    p.selected = -1;
    // 保留滚动位置：刷新/排序后视野不应该跳回顶部。
    pump(p);
  }

  function selectIndex(p, index) {
    p.selected = index;
    notify(p);
    ensureVisible(p);
    if (previewOpen) {
      const e = p.selected >= 0 ? p.entries[p.selected] : null;
      if (e && e.kind === "file") openPreviewEntry(e);
      else closePreview();
    }
  }

  function ensureVisible(p) {
    const list = p.primaryListEl;
    if (!list || p.selected < 0) return;
    const top = p.selected * ROW_H;
    if (top < list.scrollTop) list.scrollTop = top;
    else if (top + ROW_H > list.scrollTop + list.clientHeight) {
      list.scrollTop = top + ROW_H - list.clientHeight;
    }
  }

  function openEntry(p, entry) {
    if (!entry) return;
    if (entry.kind === "dir") {
      navigate(joinPath(p.path, entry.name));
    }
  }

  function navigate(path) {
    if (!path) return;
    closePreview();
    const changed = path !== activePath();
    setActivePath(path);
    if (state.view === "miller" && changed) {
      const target = getPane(path);
      if (target.selected < 0) target.autoSelect = true;
    }
    renderAll();
  }

  function newTab(path) {
    state.tabs.push({ id: crypto.randomUUID(), left: path, right: null, active: "left" });
    state.tabIndex = state.tabs.length - 1;
    renderAll();
  }

  function closeTab(index) {
    if (state.tabs.length === 1) return;
    state.tabs.splice(index, 1);
    state.tabIndex = Math.max(0, Math.min(state.tabIndex, state.tabs.length - 1));
    renderAll();
  }

  function toggleSplit() {
    const tab = currentTab();
    if (tab.right) {
      tab.right = null;
      tab.active = "left";
    } else {
      tab.right = pathOfOtherSide(tab.left);
      tab.active = "right";
    }
    renderAll();
  }

  function pathOfOtherSide(path) {
    return parentOf(path);
  }

  async function newFolder(p) {
    try {
      const name = await apiNewFolder(p.path);
      pushUndo({ label: `新建 ${name}`, run: () => apiDelete(joinPath(p.path, name), false) });
      reloadPane(p);
      const started = Date.now();
      const timer = setInterval(() => {
        const idx = p.entries.findIndex((e) => e.name === name);
        if (idx >= 0) {
          clearInterval(timer);
          selectIndex(p, idx);
        } else if (Date.now() - started > 3000) {
          clearInterval(timer);
        }
      }, 80);
    } catch (err) {
      p.error = String(err && err.message ? err.message : err);
      renderFoot(p);
    }
  }

  // ---------------- 外观设置（字体 / 字号 / 行高 / 图标 / 侧栏） ----------------

  const SETTINGS_KEY = "ae.settings";
  const DEFAULT_SETTINGS = {
    nameSize: 12,
    metaSize: 11,
    rowH: 24,
    iconW: 18,
    iconH: 14,
    iconFont: 7,
    sidebarW: 220,
    font: "mono",
  };
  let settings = { ...DEFAULT_SETTINGS };

  function loadSettings() {
    try {
      const raw = localStorage.getItem(SETTINGS_KEY);
      if (raw) settings = { ...DEFAULT_SETTINGS, ...JSON.parse(raw) };
    } catch {
      /* 隐私模式忽略 */
    }
  }

  function saveSettings() {
    try {
      localStorage.setItem(SETTINGS_KEY, JSON.stringify(settings));
    } catch {
      /* 隐私模式忽略 */
    }
  }

  function applySettings() {
    const s = document.documentElement.style;
    s.setProperty("--ui-font", settings.font === "sans" ? "var(--sans)" : "var(--mono)");
    s.setProperty("--name-size", `${settings.nameSize}px`);
    s.setProperty("--meta-size", `${settings.metaSize}px`);
    s.setProperty("--row-h", `${settings.rowH}px`);
    s.setProperty("--icon-w", `${settings.iconW}px`);
    s.setProperty("--icon-h", `${settings.iconH}px`);
    s.setProperty("--icon-font", `${settings.iconFont}px`);
    s.setProperty("--sidebar-w", `${settings.sidebarW}px`);
  }

  function settingsRow(label, options, value, onChange) {
    const row = document.createElement("label");
    row.className = "settings-row";

    const name = document.createElement("span");
    name.textContent = label;

    const select = document.createElement("select");
    for (const [v, text] of options) {
      const option = document.createElement("option");
      option.value = v;
      option.textContent = text;
      select.appendChild(option);
    }
    select.value = String(value);
    select.addEventListener("change", () => onChange(select.value));

    row.append(name, select);
    return row;
  }

  function buildSettingsPanel() {
    const card = $("#settings-card");
    if (!card) return;
    card.innerHTML = "";

    const title = document.createElement("h2");
    title.textContent = "外观与尺寸";
    card.appendChild(title);

    const sizePresets = { s: [11, 10, 6], m: [12, 11, 7], l: [13, 12, 8], xl: [14, 13, 9] };
    const iconPresets = { s: [16, 12, 6], m: [18, 14, 7], l: [22, 16, 8] };
    const sizeKey =
      Object.keys(sizePresets).find((k) => sizePresets[k][0] === settings.nameSize) || "m";
    const iconKey =
      Object.keys(iconPresets).find((k) => iconPresets[k][0] === settings.iconW) || "m";

    card.appendChild(
      settingsRow("字体", [["mono", "等宽"], ["sans", "无衬线"]], settings.font, (v) => {
        settings.font = v;
        applySettings();
        saveSettings();
      })
    );

    card.appendChild(
      settingsRow(
        "字号",
        [["s", "小"], ["m", "中"], ["l", "大"], ["xl", "特大"]],
        sizeKey,
        (v) => {
          const [n, meta, iconFont] = sizePresets[v];
          settings.nameSize = n;
          settings.metaSize = meta;
          settings.iconFont = iconFont;
          applySettings();
          saveSettings();
        }
      )
    );

    card.appendChild(
      settingsRow("行高", [["22", "紧凑"], ["24", "标准"], ["28", "宽松"]], settings.rowH, (v) => {
        settings.rowH = Number(v);
        applySettings();
        saveSettings();
      })
    );

    card.appendChild(
      settingsRow(
        "图标",
        [["s", "小"], ["m", "中"], ["l", "大"]],
        iconKey,
        (v) => {
          const [w, h, font] = iconPresets[v];
          settings.iconW = w;
          settings.iconH = h;
          settings.iconFont = font;
          applySettings();
          saveSettings();
        }
      )
    );

    card.appendChild(
      settingsRow(
        "侧栏宽度",
        [["200", "窄"], ["220", "标准"], ["260", "宽"], ["300", "更宽"]],
        String(settings.sidebarW),
        (v) => {
          settings.sidebarW = Number(v);
          applySettings();
          saveSettings();
        }
      )
    );

    card.appendChild(
      settingsRow(
        "主题",
        THEMES.map((t) => [t.id, t.name]),
        currentTheme(),
        (v) => applyTheme(v)
      )
    );

    card.appendChild(
      settingsRow(
        "视图",
        [["list", "列表"], ["miller", "多列"]],
        state.view,
        (v) => {
          state.view = v;
          try {
            localStorage.setItem(VIEW_KEY, v);
          } catch {
            /* ignore */
          }
          renderAll();
        }
      )
    );

    const foot = document.createElement("div");
    foot.className = "settings-foot";
    const done = document.createElement("button");
    done.className = "btn";
    done.textContent = "完成";
    done.addEventListener("click", closeSettings);
    foot.appendChild(done);
    card.appendChild(foot);
  }

  function openSettings() {
    buildSettingsPanel();
    $("#settings").classList.remove("hidden");
  }

  function closeSettings() {
    const el = $("#settings");
    if (el) el.classList.add("hidden");
  }

  function settingsOpen() {
    const el = $("#settings");
    return el ? !el.classList.contains("hidden") : false;
  }

  // ---------------- 传输队列 ----------------

  const transferCache = new Map();
  let transferTimer = null;

  function fmtEta(seconds) {
    if (!Number.isFinite(seconds)) return "—";
    if (seconds < 60) return `${Math.max(1, Math.round(seconds))} 秒`;
    return `${Math.round(seconds / 60)} 分`;
  }

  function startTransferPolling() {
    if (transferTimer) return;
    transferTimer = setInterval(refreshTransfers, 700);
  }

  function stopTransferPolling() {
    if (transferTimer) {
      clearInterval(transferTimer);
      transferTimer = null;
    }
  }

  function showTransfers() {
    const el = $("#transfers");
    if (!el) return;
    el.classList.remove("hidden");
    refreshTransfers();
    startTransferPolling();
  }

  function hideTransfers() {
    const el = $("#transfers");
    if (el) el.classList.add("hidden");
    stopTransferPolling();
  }

  async function refreshTransfers() {
    const body = $("#transfers-body");
    if (!body) return;

    if (!isDesktop) {
      body.innerHTML = '<div class="transfer-row">预览模式：不支持真实传输</div>';
      return;
    }

    let list;
    try {
      list = await apiTransferList();
    } catch {
      return;
    }

    const now = Date.now();
    body.innerHTML = "";
    let active = 0;

    for (const job of list) {
      const terminal = ["done", "failed", "cancelled", "skipped"].includes(job.state);
      if (!terminal) active += 1;

      const prev = transferCache.get(job.id) || { done: 0, at: now };
      const dt = Math.max(1, now - prev.at) / 1000;
      const speed = terminal ? 0 : Math.max(0, (job.done - prev.done) / dt);
      transferCache.set(job.id, { done: job.done, at: now });

      const name = job.path ? job.path.split(/[\\/]/).pop() : `任务 ${job.id}`;
      const pct = job.total ? Math.min(100, (job.done / job.total) * 100) : 0;
      const eta = job.total && speed > 1 ? (job.total - job.done) / speed : null;

      const row = document.createElement("div");
      row.className = "transfer-row";
      row.innerHTML = `
        <div class="name"><span>${escapeHtml(name)}</span><span>${job.state}</span></div>
        <div class="bar"><i style="width:${pct.toFixed(1)}%"></i></div>
        <div class="meta">
          <span>${fmtSize(job.done)} / ${job.total == null ? "?" : fmtSize(job.total)}</span>
          <span>${speed > 1 ? fmtSize(speed) + "/s" : "—"} · ${job.total ? "剩余 " + fmtEta(eta) : ""}${job.skipped && job.skipped.length ? " · 跳过 " + job.skipped.length + " 项" : ""}</span>
        </div>
      `;

      if (!terminal) {
        const actions = document.createElement("div");
        actions.className = "actions";
        const pause = document.createElement("button");
        pause.textContent = "暂停";
        pause.addEventListener("click", () => apiTransferCmd("transfer_pause", job.id));
        const resume = document.createElement("button");
        resume.textContent = "继续";
        resume.addEventListener("click", () => apiTransferCmd("transfer_resume", job.id));
        const cancel = document.createElement("button");
        cancel.textContent = "取消";
        cancel.addEventListener("click", () => apiTransferCmd("transfer_cancel", job.id));
        actions.append(pause, resume, cancel);
        row.appendChild(actions);
      }

      if (job.error) {
        const err = document.createElement("div");
        err.className = "meta";
        err.textContent = job.error;
        row.appendChild(err);
      }

      body.appendChild(row);
    }

    if (list.length === 0) {
      body.innerHTML = '<div class="transfer-row">暂无传输任务</div>';
    }
    if (active === 0) {
      setTimeout(() => {
        if (transferTimer) stopTransferPolling();
      }, 1500);
    }
  }

  async function startTransferToOtherPane() {
    const tab = currentTab();
    if (!tab.right) {
      flash("先按 Ctrl+\\ 打开双栏，再复制到另一栏");
      return;
    }
    const pane = getPane(activePath());
    const entry = selectedEntry(pane);
    if (!entry) {
      flash("先选中一个文件");
      return;
    }
    const src = joinPath(pane.path, entry.name);
    const dst = tab.active === "right" ? tab.left : tab.right;
    try {
      await apiTransferStart(src, dst);
      showTransfers();
      flash(`已加入传输队列：${entry.name}`);
    } catch (err) {
      flash(String(err && err.message ? err.message : err));
    }
  }

  // ---------------- 快速预览（空格） ----------------

  let previewOpen = false;
  let previewPath = null;

  function closePreview() {
    previewOpen = false;
    previewPath = null;
    const box = $("#preview");
    if (box) box.classList.add("hidden");
  }

  async function openPreviewEntry(entry) {
    const box = $("#preview");
    const body = $("#preview-body");
    if (!box || !body) return;

    const full = joinPath(activePath(), entry.name);
    previewPath = full;
    $("#preview-name").textContent = entry.name;
    $("#preview-meta").textContent = `${fmtSize(entry.size)} · ${fmtTime(entry.mtimeMs)}`;
    body.textContent = "读取中…";
    box.classList.remove("hidden");

    // 图片走 data URL 内嵌；其余走文本前缀。
    if (typeOf(entry).cat === "image") {
      try {
        const url = await apiImageDataUrl(full);
        if (previewPath !== full) return;
        if (!url) {
          body.textContent = "图片过大或格式不支持内嵌预览（单张上限 8MB，支持 png/jpg/gif/webp/bmp/svg/ico/avif）。";
          return;
        }
        const img = document.createElement("img");
        img.className = "preview-img";
        img.src = url;
        img.alt = entry.name;
        body.replaceChildren(img);
      } catch (err) {
        body.textContent = String(err && err.message ? err.message : err);
      }
      return;
    }

    try {
      const r = await apiPreview(full);
      // 期间用户可能已经切走：只渲染仍然是当前目标的结果。
      if (previewPath !== full) return;
      const text = r.isBinary
        ? "二进制文件，暂不支持文本预览。"
        : r.text + (r.truncated ? "\n\n…（已截断，仅显示前 64KB）" : "");
      const pre = document.createElement("pre");
      pre.className = "preview-text";
      pre.textContent = text;
      body.replaceChildren(pre);
    } catch (err) {
      body.textContent = String(err && err.message ? err.message : err);
    }
  }

  function togglePreview() {
    if (previewOpen) {
      closePreview();
      return;
    }
    const p = getPane(activePath());
    const e = selectedEntry(p);
    if (!e || e.kind !== "file") return;
    previewOpen = true;
    openPreviewEntry(e);
  }

  // ---------------- 撤销（Ctrl+Z） ----------------

  const undoStack = [];

  function pushUndo(item) {
    undoStack.push(item);
    if (undoStack.length > 100) undoStack.shift();
  }

  let flashTimer = null;
  function flash(message) {
    const el = $("#toast");
    if (!el) return;
    el.textContent = message;
    el.classList.remove("hidden");
    if (flashTimer) clearTimeout(flashTimer);
    flashTimer = setTimeout(() => el.classList.add("hidden"), 2400);
  }

  async function undoLast() {
    const item = undoStack.pop();
    if (!item) {
      flash("没有可撤销的操作");
      return;
    }
    try {
      await item.run();
      flash(`已撤销：${item.label}`);
    } catch (err) {
      flash(`撤销失败：${err && err.message ? err.message : err}`);
    }
    closePreview();
    renderAll();
  }

  // ---------------- 文件操作（复制 / 剪切 / 删除 / 重命名） ----------------

  const clipboard = { path: null, mode: "copy", kind: "file" };

  function selectedEntry(p) {
    return p.selected >= 0 ? p.entries[p.selected] : null;
  }

  function fail(p, err) {
    p.error = String(err && err.message ? err.message : err);
    notify(p);
  }

  function copySelected(p) {
    const e = selectedEntry(p);
    if (!e) return;
    clipboard.path = joinPath(p.path, e.name);
    clipboard.mode = "copy";
    clipboard.kind = e.kind;
    renderStatus();
    // 同步写系统剪贴板，资源管理器可以直接粘贴；失败不影响应用内剪贴板。
    apiClipboardWrite([clipboard.path]).catch((err) => {
      flash(`写系统剪贴板失败：${err && err.message ? err.message : err}`);
    });
  }

  /** 冲突询问对话框：返回 overwrite / skip / rename，取消返回 null。 */
  function askConflict(conflicts) {
    return new Promise((resolve) => {
      const backdrop = document.createElement("div");
      backdrop.className = "conflict-backdrop";
      const preview = conflicts
        .slice(0, 5)
        .map((p) => escapeHtml(p.split(/[\\/]/).pop() || p))
        .join("、");
      backdrop.innerHTML = `
        <div class="conflict-dialog" role="dialog" aria-modal="true">
          <h3>目标已存在同名项</h3>
          <p class="muted">${conflicts.length} 项冲突：${preview}${conflicts.length > 5 ? " …" : ""}</p>
          <div class="conflict-actions">
            <button data-policy="overwrite">覆盖</button>
            <button data-policy="skip">跳过</button>
            <button data-policy="rename" class="primary">重命名</button>
            <button data-policy="" class="muted">取消</button>
          </div>
        </div>`;
      const finish = (value) => {
        backdrop.remove();
        document.removeEventListener("keydown", onKey, true);
        resolve(value);
      };
      const onKey = (ev) => {
        if (ev.key === "Escape") {
          ev.preventDefault();
          ev.stopPropagation();
          finish(null);
        }
      };
      backdrop.addEventListener("click", (ev) => {
        if (ev.target === backdrop) return finish(null);
        const btn = ev.target.closest("button[data-policy]");
        if (!btn) return;
        finish(btn.dataset.policy || null);
      });
      document.addEventListener("keydown", onKey, true);
      document.body.appendChild(backdrop);
    });
  }

  async function pastePaths(p, paths, mode) {
    if (!paths.length) return;
    const existing = new Set(p.entries.map((e) => e.name));
    const undoable = paths.filter((path) => {
      const name = path.split(/[\\/]/).pop() || path;
      return !existing.has(name);
    });
    try {
      let result = await apiPaste(paths, p.path, mode, "ask");
      if (result.askRequired) {
        const policy = await askConflict(result.conflicts);
        if (!policy) return;
        result = await apiPaste(paths, p.path, mode, policy);
      }
      if (result.taskIds && result.taskIds.length) {
        showTransfers();
        flash(`已加入${mode === "move" ? "移动" : "复制"}队列：${paths.length} 项`);
        for (const path of undoable) {
          const name = path.split(/[\\/]/).pop() || path;
          const target = joinPath(p.path, name);
          pushUndo(
            mode === "move"
              ? { label: `移动 ${name}`, run: () => apiMove(target, parentOf(path), "rename") }
              : { label: `复制 ${name}`, run: () => apiDelete(target, false) }
          );
        }
        if (mode === "move") clipboard.path = null;
      }
      reloadPane(p);
    } catch (err) {
      fail(p, err);
    }
  }

  async function pasteInto(p) {
    // 优先读系统剪贴板（与资源管理器互通）；没有文件时退回应用内剪贴板。
    let paths = [];
    try {
      paths = await apiClipboardRead();
    } catch (err) {
      flash(`读系统剪贴板失败：${err && err.message ? err.message : err}`);
    }
    if (!paths.length && clipboard.path) paths = [clipboard.path];
    if (!paths.length) {
      flash("剪贴板里没有文件");
      return;
    }
    const internalMatch =
      clipboard.path && paths.some((path) => path.toLowerCase() === clipboard.path.toLowerCase());
    const mode = internalMatch && clipboard.mode === "move" ? "move" : "copy";
    await pastePaths(p, paths, mode);
  }

  async function deleteSelected(p, permanent = false) {
    const e = selectedEntry(p);
    if (!e) return;
    if (permanent && !window.confirm(`永久删除「${e.name}」？无法从回收站恢复。`)) return;

    const full = joinPath(p.path, e.name);
    try {
      const out = await apiDelete(full, permanent);
      if (permanent) {
        flash(`已永久删除：${e.name}`);
      } else {
        pushUndo({
          label: `删除 ${e.name}`,
          run: () => apiRestore(out.kind, out.id, full),
        });
        if (out.kind === "quarantine") {
          flash(`回收站不可用（${out.note || "权限受限"}），已移入私有回收区：${e.name}`);
        } else {
          flash(`已移入回收站：${e.name}（Ctrl+Z 或资源管理器可还原）`);
        }
      }
      reloadPane(p);
    } catch (err) {
      fail(p, err);
    }
  }

  async function renameSelected(p) {
    const e = selectedEntry(p);
    if (!e) return;
    const name = window.prompt("重命名为", e.name);
    if (!name || name === e.name) return;
    try {
      const newPath = await apiRename(joinPath(p.path, e.name), name);
      pushUndo({ label: `重命名 ${e.name}`, run: () => apiRename(newPath, e.name) });
      flash(`已重命名：${name}（Ctrl+Z 撤销）`);
      reloadPane(p);
      const started = Date.now();
      const timer = setInterval(() => {
        const idx = p.entries.findIndex((x) => x.name === name);
        if (idx >= 0) {
          clearInterval(timer);
          selectIndex(p, idx);
        } else if (Date.now() - started > 3000) {
          clearInterval(timer);
        }
      }, 80);
    } catch (err) {
      fail(p, err);
    }
  }

  // ---------------- 键盘 ----------------

  function moveSelection(delta) {
    const p = getPane(activePath());
    if (!p.entries.length) return;
    const next = Math.max(0, Math.min(p.entries.length - 1, p.selected + delta));
    selectIndex(p, next);
  }

  function onKey(e) {
    const tag = document.activeElement ? document.activeElement.tagName : "";
    if (tag === "INPUT" || tag === "TEXTAREA") return;

    const p = getPane(activePath());
    if (e.ctrlKey && e.key === ",") {
      e.preventDefault();
      if (settingsOpen()) closeSettings();
      else openSettings();
      return;
    }
    if (e.key === "Escape" && settingsOpen()) {
      closeSettings();
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "l") {
      e.preventDefault();
      if (p.openPathEditor) p.openPathEditor();
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "z") {
      e.preventDefault();
      undoLast();
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "h") {
      e.preventDefault();
      state.showHidden = !state.showHidden;
      try {
        localStorage.setItem("ae.hidden", state.showHidden ? "1" : "0");
      } catch {
        /* 隐私模式忽略 */
      }
      // 让所有已缓存目录失效，可见面板重新加载时会按新规则过滤。
      for (const pane of panes.values()) {
        pane.entries = [];
        pane.total = null;
        pane.cursor = null;
        pane.done = false;
        pane.pumping = false;
        pane.selected = -1;
        pane.error = null;
      }
      renderAll();
      return;
    }
    if (e.ctrlKey && e.shiftKey && /^[1-4]$/.test(e.key)) {
      e.preventDefault();
      const pick = THEMES[Number(e.key) - 1];
      if (pick) applyTheme(pick.id);
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "t") {
      e.preventDefault();
      newTab(activePath());
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "m") {
      e.preventDefault();
      toggleView();
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "w") {
      e.preventDefault();
      closeTab(state.tabIndex);
      return;
    }
    if (e.ctrlKey && e.key === "\\") {
      e.preventDefault();
      toggleSplit();
      return;
    }
    if (e.key === "Tab" && currentTab().right) {
      e.preventDefault();
      focusPane(currentTab().active === "left" ? "right" : "left");
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      moveSelection(1);
      return;
    }
    if (e.key === "Delete") {
      e.preventDefault();
      deleteSelected(p, e.shiftKey);
      return;
    }
    if (e.key === " ") {
      e.preventDefault();
      togglePreview();
      return;
    }
    if (e.key === "Escape") {
      closePreview();
      return;
    }
    if (e.key === "F2") {
      e.preventDefault();
      renameSelected(p);
      return;
    }
    if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "c") {
      e.preventDefault();
      startTransferToOtherPane();
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "c") {
      e.preventDefault();
      copySelected(p);
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "v") {
      e.preventDefault();
      pasteInto(p);
      return;
    }
    if (e.key === "ArrowUp") {
      e.preventDefault();
      moveSelection(-1);
      return;
    }
    if (e.key === "PageDown") {
      e.preventDefault();
      moveSelection(15);
      return;
    }
    if (e.key === "PageUp") {
      e.preventDefault();
      moveSelection(-15);
      return;
    }
    if (e.key === "Home") {
      e.preventDefault();
      selectIndex(p, 0);
      return;
    }
    if (e.key === "End") {
      e.preventDefault();
      if (p.entries.length) selectIndex(p, p.entries.length - 1);
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      if (p.selected >= 0) openEntry(p, p.entries[p.selected]);
      return;
    }
    if (e.key === "Backspace") {
      e.preventDefault();
      navigate(parentOf(activePath()));
      return;
    }
    if (e.key === "F5") {
      e.preventDefault();
      reloadPane(p);
      return;
    }
    if (e.key === "F7") {
      e.preventDefault();
      newFolder(p);
    }
  }

  // ---------------- 启动 ----------------

  async function boot() {
    document.addEventListener("keydown", onKey);
    const closeBtn = $("#preview-close");
    if (closeBtn) closeBtn.addEventListener("click", closePreview);
    const settingsBtn = $("#settings-open");
    if (settingsBtn) settingsBtn.addEventListener("click", openSettings);
    const transfersClose = $("#transfers-close");
    if (transfersClose) transfersClose.addEventListener("click", hideTransfers);
    const settingsLayer = $("#settings");
    if (settingsLayer) {
      settingsLayer.addEventListener("click", (e) => {
        if (e.target === settingsLayer) closeSettings();
      });
    }
    window.addEventListener("resize", () => {
      for (const p of panes.values()) notify(p);
    });

    loadSettings();
    applySettings();

    try {
      state.places = await apiPlaces();
    } catch {
      state.places = [];
    }

    const hash = location.hash.replace(/^#/, "");
    const home = (state.places.find((x) => x.kind === "home") || state.places[0] || {}).path || "C:\\";
    const hashPath = /(?:^|&)path=([^&]+)/.exec(hash);
    const session = hashPath ? null : loadSession();

    if (session) {
      state.tabs = session.tabs;
      state.tabIndex = session.tabIndex;
    } else {
      const initial = hashPath ? decodeURIComponent(hashPath[1]) : home;
      state.tabs = [{ id: crypto.randomUUID(), left: initial, right: null, active: "left" }];
      state.tabIndex = 0;
    }

    // 主题优先，避免首帧闪烁
    const hashTheme = /(?:^|&)theme=([a-z]+)/.exec(hash);
    let savedTheme = null;
    try {
      savedTheme = localStorage.getItem(THEME_KEY);
    } catch {
      /* 隐私模式忽略 */
    }
    applyTheme(hashTheme ? hashTheme[1] : savedTheme || "night");

    let savedView = null;
    try {
      savedView = localStorage.getItem(VIEW_KEY);
    } catch {
      /* 隐私模式忽略 */
    }
    state.view = savedView === "miller" ? "miller" : "list";
    if (hash.split("&").includes("miller")) state.view = "miller";

    try {
      state.showHidden = localStorage.getItem("ae.hidden") === "1";
    } catch {
      state.showHidden = false;
    }

    const envEl = $("#env");
    if (envEl) envEl.textContent = isDesktop ? home : "浏览器预览（假数据）";
    renderAll();

    // 目录自动刷新：只轮询当前目录的时间戳（NTFS 下增删改名会更新目录 mtime），2 秒一次。
    setInterval(async () => {
      if (document.hidden) return;
      const p = getPane(activePath());
      if (p.pumping || !p.entries.length) return;
      try {
        const stamp = await apiStamp(p.path);
        if (stamp == null) return;
        if (p.stamp != null && stamp !== p.stamp) reloadPane(p);
        p.stamp = stamp;
      } catch {
        /* 目录可能已被删除或不可读，忽略这一轮 */
      }
    }, 2000);

    // 方便截图/演示：URL 加 #split 直接进双栏。
    if (hash.split("&").includes("split")) toggleSplit();
  }

  boot().catch((err) => showFatal(err && err.message ? err.message : String(err)));
})();
