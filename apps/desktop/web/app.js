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

    if (opts.filter) {
      const f = opts.filter.toLowerCase();
      const re = /[*?]/.test(f)
        ? new RegExp("^" + f.replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".") + "$")
        : null;
      for (let i = rows.length - 1; i >= 0; i--) {
        const n = rows[i].name.toLowerCase();
        if (re ? !re.test(n) : !n.includes(f)) rows.splice(i, 1);
      }
    }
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
      filter: opts.filter || null,
    });
  }

  async function apiPlaces() {
    if (!isDesktop) {
      return [
        { name: "主目录", path: "C:\\Users\\USER", kind: "home" },
        { name: "下载", path: "C:\\Users\\USER\\Downloads", kind: "folder" },
        { name: "桌面", path: "C:\\Users\\USER\\Desktop", kind: "folder" },
        { name: "C:", path: "C:\\", kind: "drive", free: 182e9, total: 512e9 },
        { name: "D:", path: "D:\\", kind: "drive", free: 40e9, total: 1000e9 },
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

  async function apiDirRevision(path) {
    if (!isDesktop) return null;
    return invoke("dir_revision", { path });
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
    if (!isDesktop) return { paths: [], moving: false };
    return invoke("clipboard_read");
  }

  async function apiClipboardWrite(paths, moving = false) {
    if (!isDesktop) return;
    return invoke("clipboard_write_files", { paths, moving });
  }

  async function apiSetDropZones(zones) {
    if (!isDesktop) return;
    return invoke("set_drop_zones", { zones });
  }

  async function apiDropPending() {
    if (!isDesktop) return [];
    return invoke("drop_pending");
  }

  async function apiDropResolve(id, policy) {
    if (!isDesktop) return [];
    return invoke("drop_resolve", { id, policy });
  }

  async function apiDropDiscard(id) {
    if (!isDesktop) return;
    return invoke("drop_discard", { id });
  }

  async function apiPaste(paths, dstDir, mode, policy) {
    if (!isDesktop) throw new Error("浏览器预览模式没有真实粘贴");
    return invoke("paste_paths", { paths, dstDir, mode, policy });
  }

  async function apiDragStart(paths, moving = false) {
    if (!isDesktop) return;
    return invoke("drag_start", { paths, moving });
  }

  async function apiOpenPath(path) {
    if (!isDesktop) throw new Error("浏览器预览模式不能打开文件");
    return invoke("open_path", { path });
  }

  async function apiReveal(path) {
    if (!isDesktop) return;
    return invoke("reveal_path", { path });
  }

  // 系统右键菜单 / 属性：后端在隔离子进程里弹出，扩展崩溃或挂死不影响本窗口。
  async function apiShellMenu(paths, extended = false) {
    if (!isDesktop) throw new Error("浏览器预览模式没有系统菜单");
    return invoke("shell_menu", { paths, extended });
  }

  async function apiShellProperties(paths) {
    if (!isDesktop) throw new Error("浏览器预览模式没有系统属性");
    return invoke("shell_properties", { paths });
  }

  async function apiPrefs() {
    if (!isDesktop) return { favorites: [], history: [], dropPolicy: "rename" };
    return invoke("prefs_get");
  }

  async function apiFavoriteToggle(path, name, kind, group = "") {
    if (!isDesktop) return true;
    return invoke("favorite_toggle", { path, name, kind, group });
  }

  async function apiFavoriteSetGroup(path, group) {
    if (!isDesktop) return true;
    return invoke("favorite_set_group", { path, group });
  }

  async function apiHistoryClear() {
    if (!isDesktop) return;
    return invoke("history_clear");
  }

  async function apiBatchPreview(paths, rule) {
    if (!isDesktop) throw new Error("浏览器预览模式没有批量重命名");
    return invoke("batch_rename_preview", { paths, rule });
  }

  async function apiBatchApply(paths, rule) {
    if (!isDesktop) throw new Error("浏览器预览模式没有批量重命名");
    return invoke("batch_rename_apply", { paths, rule });
  }

  async function apiBatchReverse(pairs) {
    if (!isDesktop) return;
    return invoke("batch_rename_reverse", { pairs });
  }

  async function apiSearchStart(root, query, includeHidden) {
    if (!isDesktop) throw new Error("浏览器预览模式没有真实搜索");
    return invoke("search_start", { root, query, includeHidden });
  }

  async function apiSearchPoll(id, since) {
    if (!isDesktop) throw new Error("浏览器预览模式没有真实搜索");
    return invoke("search_poll", { id, since });
  }

  async function apiSearchCancel(id) {
    if (!isDesktop) return;
    return invoke("search_cancel", { id });
  }

  async function apiSearchClose(id) {
    if (!isDesktop) return;
    return invoke("search_close", { id });
  }

  // 全盘秒搜（MFT 索引）。浏览器预览模式给假数据，方便看界面。
  async function apiMftStatus() {
    if (!isDesktop)
      return { elevated: false, building: false, live: true, liveApplied: 37, drives: [{ root: "C:\\", count: 812345, builtAtMs: Date.now() - 86400e3, syncedAtMs: Date.now() - 120e3, journal: true }], available: ["C:", "D:"] };
    return invoke("mft_status");
  }

  async function apiMftBuild(mode = "sync") {
    if (!isDesktop) throw new Error("浏览器预览模式不能建立全盘索引");
    return invoke("mft_build", { mode });
  }

  async function apiMftSearch(query, includeHidden, scope) {
    if (!isDesktop) {
      const names = ["README.md", "app.js", "styles.css", "main.rs", "Cargo.toml", "notes", "report-2026.docx"];
      const q = query.toLowerCase();
      const hits = names
        .filter((n) => n.toLowerCase().includes(q.split(" ")[0]))
        .map((n) => ({ name: n, path: `C:\\Users\\demo\\Projects\\${n}`, isDir: !n.includes(".") }));
      return { hits, total: hits.length, elapsedMs: 3, indexed: 812345 };
    }
    return invoke("mft_search", { query, includeHidden, scope: scope || null, limit: 500 });
  }

  async function apiThumbnail(path, size, token) {
    if (!isDesktop) return null;
    return invoke("thumbnail", { path, size, token });
  }

  async function apiThumbnailCancel(token) {
    if (!isDesktop) return;
    return invoke("thumbnail_cancel", { token });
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
        tabs: state.tabs.map((t) => ({ left: t.left, right: t.right, active: t.active, sync: Boolean(t.sync), views: t.views || null })),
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
          sync: Boolean(t.sync),
          views: t.views && typeof t.views === "object" ? { left: t.views.left === "grid" ? "grid" : "list", right: t.views.right === "grid" ? "grid" : "list" } : undefined,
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
    prefs: { favorites: [], history: [], dropPolicy: "rename" },
    nav: { stack: [], index: -1 },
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
        selection: new Set(),
        anchor: -1,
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
    const cur = activePath();
    renderPlaceList($("#places"), state.places, cur);
    renderFavorites(cur);
    renderTagList();
    renderHistory(cur);
  }

  // ---------------- 颜色标签 ----------------

  const TAG_COLORS = [
    ["red", "红"],
    ["orange", "橙"],
    ["yellow", "黄"],
    ["green", "绿"],
    ["blue", "蓝"],
    ["purple", "紫"],
  ];
  const tags = new Map(); // 小写路径 → { path, color }

  async function loadTags() {
    if (!isDesktop) {
      tags.set("c:\\users\\user\\notes.md", { path: "C:\\Users\\USER\\notes.md", color: "red" });
      tags.set("c:\\users\\user\\esp32", { path: "C:\\Users\\USER\\esp32", color: "blue" });
      return;
    }
    try {
      const list = await invoke("tags_get");
      tags.clear();
      for (const t of list) tags.set(t.path.toLowerCase(), t);
    } catch {
      /* 读不到标签不影响浏览 */
    }
  }

  function tagOf(full) {
    const t = tags.get(full.toLowerCase());
    return t ? t.color : "";
  }

  async function setTags(paths, color) {
    for (const path of paths) {
      if (color) tags.set(path.toLowerCase(), { path, color });
      else tags.delete(path.toLowerCase());
    }
    renderAll();
    if (!isDesktop) return;
    try {
      await invoke("tags_set", { paths, color });
    } catch (err) {
      flash(`保存标签失败：${err && err.message ? err.message : err}`);
    }
  }

  function moveTags(from, to) {
    const fk = from.toLowerCase();
    let moved = false;
    for (const [k, t] of [...tags]) {
      if (k === fk || k.startsWith(fk + "\\")) {
        tags.delete(k);
        const np = to + t.path.slice(from.length);
        tags.set(np.toLowerCase(), { path: np, color: t.color });
        moved = true;
      }
    }
    if (moved && isDesktop) invoke("tags_move", { from, to }).catch(() => {});
  }

  function showTagMenu(paths, x, y) {
    const current = paths.length === 1 ? tagOf(paths[0]) : "";
    showContextMenu(
      x,
      y,
      TAG_COLORS.map(([c, label]) => ({
        label: `${current === c ? "✓ " : ""}${label}`,
        swatch: c,
        action: () => setTags(paths, c),
      })).concat([{ separator: true }, { label: "移除标签", action: () => setTags(paths, "") }])
    );
  }

  function renderTagList() {
    const box = $("#tags");
    if (!box) return;
    box.innerHTML = "";
    const counts = new Map();
    for (const t of tags.values()) counts.set(t.color, (counts.get(t.color) || 0) + 1);
    const row = document.createElement("div");
    row.className = "tag-row";
    for (const [c, label] of TAG_COLORS) {
      const b = document.createElement("button");
      b.className = `tag-chip tag-${c}` + (counts.get(c) ? "" : " empty");
      b.title = `${label}色标签：${counts.get(c) || 0} 项（点击列出）`;
      b.setAttribute("aria-label", b.title);
      const dot = document.createElement("i");
      dot.className = "tag-chip-dot";
      b.appendChild(dot);
      if (counts.get(c)) {
        const n = document.createElement("span");
        n.textContent = String(counts.get(c));
        b.appendChild(n);
      }
      b.addEventListener("click", () => showTagged(c, label));
      row.appendChild(b);
    }
    box.appendChild(row);
  }

  function showTagged(color, label) {
    openSearch(activePath(), "dir");
    const items = [...tags.values()].filter((t) => t.color === color);
    const results = $("#search-results");
    if (results) results.innerHTML = "";
    appendSearchHits(
      items.map((t) => ({ name: baseName(t.path), path: t.path, is_dir: !/\.[^\\.]+$/.test(baseName(t.path)) }))
    );
    setSearchStatus(`${label}色标签 · ${items.length} 项${items.length ? "" : "（右键文件 → 颜色标签）"}`);
  }

  // ---------------- 图标（自绘 SVG，24 网格、1.6 描边、跟随文字颜色） ----------------

  const ICONS = {
    back: "M15 5l-7 7 7 7",
    forward: "M9 5l7 7-7 7",
    up: "M12 19V6M6 11l6-6 6 6",
    search: "M10.5 17a6.5 6.5 0 1 0 0-13 6.5 6.5 0 0 0 0 13zM15.5 15.5L20 20",
    refresh: "M19 12a7 7 0 1 1-2.05-4.95M19 4v4h-4",
    "folder-plus": "M3 7.5A1.5 1.5 0 0 1 4.5 6H9l2 2h8.5A1.5 1.5 0 0 1 21 9.5v8a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5zM12 11v5M9.5 13.5h5",
    split: "M4 5h16v14H4zM12 5v14",
    single: "M4 5h16v14H4z",
    home: "M4 11l8-6.5 8 6.5M6 9.5V19h4.5v-5h3v5H18V9.5",
    folder: "M3 7.5A1.5 1.5 0 0 1 4.5 6H9l2 2h8.5A1.5 1.5 0 0 1 21 9.5v8a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z",
    download: "M12 4v11M7 10.5l5 5 5-5M5 19.5h14",
    desktop: "M4 5h16v11H4zM9 20h6M12 16v4",
    document: "M7 3.5h7l4 4V20.5H7zM14 3.5V8h4M9.5 12h5M9.5 15.5h5",
    image: "M4 5h16v14H4zM4 16l5-5 4 4 2.5-2.5L20 17M15.5 9.5h.01",
    drive: "M4 7h16v10H4zM4 13h16M16.5 15.2h.01M13.5 15.2h.01",
    network: "M5 6h14v8H5zM12 14v3M7 20h10M12 17v3",
    star: "M12 4.5l2.3 4.7 5.2.8-3.75 3.65.9 5.15L12 16.4l-4.65 2.4.9-5.15L4.5 10l5.2-.8z",
    clock: "M12 20a8 8 0 1 0 0-16 8 8 0 0 0 0 16zM12 8v4.5l3 2",
    settings: "M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4",
    keyboard: "M3.5 7h17v10h-17zM7 10.5h.01M10 10.5h.01M13 10.5h.01M16 10.5h.01M8 14h8",
    terminal: "M4 5h16v14H4zM7.5 9.5l3 2.5-3 2.5M12.5 15h4",
    close: "M6 6l12 12M18 6L6 18",
    link: "M10 14a4 4 0 0 0 5.66 0l3-3a4 4 0 0 0-5.66-5.66l-1 1M14 10a4 4 0 0 0-5.66 0l-3 3a4 4 0 0 0 5.66 5.66l1-1",
    swap: "M7 7h12l-3-3M17 17H5l3 3",
    grid: "M4.5 4.5h6v6h-6zM13.5 4.5h6v6h-6zM4.5 13.5h6v6h-6zM13.5 13.5h6v6h-6z",
  };

  function svgIcon(name, size = 16) {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("width", String(size));
    svg.setAttribute("height", String(size));
    svg.setAttribute("aria-hidden", "true");
    svg.classList.add("ic");
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", ICONS[name] || ICONS.folder);
    svg.appendChild(path);
    return svg;
  }

  /** 把容器里所有 [data-icon] 按钮填上图标（模板克隆后调用一次）。 */
  function fillIcons(rootEl) {
    for (const el of rootEl.querySelectorAll("[data-icon]")) {
      if (el.querySelector("svg.ic")) continue;
      el.textContent = "";
      el.appendChild(svgIcon(el.dataset.icon, 15));
    }
  }

  function placeElement(label, path, glyphText, active, title) {
    const el = document.createElement("div");
    el.className = "place" + (active ? " active" : "");
    el.title = title || path;
    const glyph = document.createElement("span");
    glyph.className = "place-glyph";
    if (ICONS[glyphText]) glyph.appendChild(svgIcon(glyphText, 15));
    else glyph.textContent = glyphText;
    const name = document.createElement("span");
    name.className = "place-name";
    name.textContent = label;
    el.append(glyph, name);
    return el;
  }

  function renderPlaceList(box, places, cur) {
    if (!box) return;
    box.innerHTML = "";
    for (const place of places) {
      const known = { 桌面: "desktop", 下载: "download", 文档: "document", 图片: "image" };
      const glyph =
        place.kind === "drive" ? "drive" : place.kind === "network" ? "network" : place.kind === "home" ? "home" : known[place.name] || "folder";
      const el = placeElement(place.name, place.path, glyph, place.path === cur);
      el.addEventListener("click", () => navigate(place.path));
      if (place.total) {
        // 盘符容量条：已用比例，超过 90% 变警示色；悬停看具体数字。
        const used = 1 - place.free / place.total;
        const bar = document.createElement("span");
        bar.className = "drive-bar" + (used > 0.9 ? " full" : "");
        const fill = document.createElement("i");
        fill.style.width = `${(used * 100).toFixed(1)}%`;
        bar.appendChild(fill);
        const meta = document.createElement("span");
        meta.className = "drive-free";
        meta.textContent = `${fmtSize(place.free)} 可用`;
        el.title = `${place.path}\n可用 ${fmtSize(place.free)} / 共 ${fmtSize(place.total)}（已用 ${(used * 100).toFixed(0)}%）`;
        el.classList.add("has-drive-bar");
        el.append(meta, bar);
      }
      box.appendChild(el);
    }
  }

  function isFavorite(path) {
    return state.prefs.favorites.some(
      (f) => f.path.toLowerCase() === String(path).toLowerCase()
    );
  }

  function renderFavorites(cur) {
    const box = $("#favorites");
    if (!box) return;
    box.innerHTML = "";
    if (!state.prefs.favorites.length) {
      const empty = document.createElement("div");
      empty.className = "place empty";
      empty.textContent = "右键文件夹 → 收藏";
      box.appendChild(empty);
      return;
    }
    const groups = new Map();
    for (const favorite of state.prefs.favorites) {
      const group = favorite.group || "";
      if (!groups.has(group)) groups.set(group, []);
      groups.get(group).push(favorite);
    }
    const keys = [...groups.keys()].sort((a, b) => {
      if (a === "") return -1;
      if (b === "") return 1;
      return a.localeCompare(b);
    });
    for (const group of keys) {
      if (keys.length > 1 || group) {
        const label = document.createElement("div");
        label.className = "fav-group-label";
        label.textContent = group || "默认分组";
        box.appendChild(label);
      }
      for (const fav of groups.get(group)) {
        const el = placeElement(fav.name || fav.path, fav.path, "star", fav.path === cur);
        el.addEventListener("click", () => navigate(fav.path));
        const remove = document.createElement("button");
        remove.className = "place-remove";
        remove.textContent = "×";
        remove.title = "取消收藏";
        remove.addEventListener("click", (e) => {
          e.stopPropagation();
          toggleFavorite(fav.path, fav.name, fav.kind, fav.group || "");
        });
        el.appendChild(remove);
        box.appendChild(el);
      }
    }
  }

  function renderHistory(cur) {
    const box = $("#history");
    if (!box) return;
    box.innerHTML = "";
    const items = state.prefs.history.slice(0, 12);
    if (!items.length) {
      const empty = document.createElement("div");
      empty.className = "place empty";
      empty.textContent = "还没有访问记录";
      box.appendChild(empty);
      return;
    }
    for (const path of items) {
      const label = path.replace(/\\$/, "").split("\\").pop() || path;
      const el = placeElement(label, path, "clock", path === cur, path);
      el.addEventListener("click", () => navigate(path));
      box.appendChild(el);
    }
  }

  async function refreshPrefs() {
    try {
      state.prefs = await apiPrefs();
    } catch {
      /* 配置不可用不阻塞浏览 */
    }
    renderSidebar();
  }

  async function toggleFavorite(path, name, kind, group = "") {
    try {
      const added = await apiFavoriteToggle(path, name, kind, group);
      if (added) {
        state.prefs.favorites.unshift({ path, name, kind, group });
      } else {
        state.prefs.favorites = state.prefs.favorites.filter(
          (f) => f.path.toLowerCase() !== path.toLowerCase()
        );
      }
      renderSidebar();
      flash(added ? `已收藏：${name}` : `已取消收藏：${name}`);
    } catch (err) {
      flash(`收藏失败：${err && err.message ? err.message : err}`);
    }
  }

  async function favoriteGroupPrompt(path, name, kind) {
    const group = window.prompt("收藏到分组（留空 = 默认分组）", "");
    if (group === null) return;
    if (!isFavorite(path)) {
      await toggleFavorite(path, name, kind, group.trim());
      return;
    }
    try {
      const changed = await apiFavoriteSetGroup(path, group.trim());
      if (changed) {
        const favorite = state.prefs.favorites.find(
          (f) => f.path.toLowerCase() === path.toLowerCase()
        );
        if (favorite) favorite.group = group.trim();
      }
      renderSidebar();
      flash(group.trim() ? `已移到分组：${group.trim()}` : "已移到默认分组");
    } catch (err) {
      flash(`修改分组失败：${err && err.message ? err.message : err}`);
    }
  }

  function recordLocalHistory(path) {
    if (!path) return;
    const lower = path.toLowerCase();
    const next = [path, ...state.prefs.history.filter((p) => p.toLowerCase() !== lower)];
    state.prefs.history = next.slice(0, 50);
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
    fillIcons(root);
    {
      // 无路可退时按钮变淡（Grids 同款）；同步按钮反映当前状态
      const nav = navOf(currentTab(), side);
      const q = (a) => root.querySelector(`[data-act="${a}"]`);
      if (q("back")) q("back").disabled = nav.index <= 0;
      if (q("forward")) q("forward").disabled = nav.index >= nav.stack.length - 1;
      if (q("up")) q("up").disabled = parentOf(path) === path || !parentOf(path);
      const sync = q("sync");
      if (sync) {
        sync.classList.toggle("on", Boolean(currentTab().sync));
        sync.addEventListener("click", (e) => {
          e.stopPropagation();
          toggleSync();
        });
      }
      const swap = q("swap");
      if (swap) {
        swap.addEventListener("click", (e) => {
          e.stopPropagation();
          swapPanes();
        });
      }
    }

    const colhead = root.querySelector(".colhead");
    p.root = root;
    buildColhead(colhead, p, root);
    updateQuickFilterBar(p);
    colhead.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      showColMenu(e.clientX, e.clientY);
    });
    colhead.addEventListener("click", (e) => {
      const btn = e.target.closest("[data-sort]");
      if (!btn || btn.dataset.dragged) return;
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

    root.querySelector('[data-act="back"]').addEventListener("click", () => goBack());
    root.querySelector('[data-act="forward"]').addEventListener("click", () => goForward());
    root.querySelector('[data-act="up"]').addEventListener("click", () => navigate(parentOf(p.path)));
    root.querySelector('[data-act="search"]').addEventListener("click", () => openSearch(p.path));
    root.querySelector('[data-act="reload"]').addEventListener("click", () => reloadPane(p));
    root.querySelector('[data-act="newfolder"]').addEventListener("click", () => newFolder(p));
    root.querySelector(".pane-actions").appendChild(makeViewButton());

    const list = root.querySelector(".list");
    const rows = root.querySelector(".rows");
    const spacer = root.querySelector(".spacer");
    const foot = root.querySelector(".pane-foot");

    const els = { listEl: list, rowsEl: rows, spacerEl: spacer, side };
    root.classList.toggle("grid-mode", viewModeOf(side) === "grid");
    {
      const gb = document.createElement("button");
      gb.className = "btn" + (viewModeOf(side) === "grid" ? " on" : "");
      gb.title = viewModeOf(side) === "grid" ? "切换到列表 (Ctrl+Shift+G)" : "切换到缩略图网格 (Ctrl+Shift+G)";
      gb.setAttribute("aria-label", gb.title);
      gb.appendChild(svgIcon("grid", 15));
      gb.addEventListener("click", (e) => {
        e.stopPropagation();
        toggleGridView(side);
      });
      root.querySelector(".pane-actions").appendChild(gb);
    }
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
      const idx = Number(row.dataset.index);
      focusPane(side);
      if (e.ctrlKey || e.metaKey) {
        toggleSelection(p, idx);
        notify(p);
        return;
      }
      if (e.shiftKey) {
        extendSelection(p, idx);
        notify(p);
        return;
      }
      selectIndex(p, idx);
    });

    list.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      const row = e.target.closest(".row");
      if (!row) {
        showBlankMenu(p, e.clientX, e.clientY);
        return;
      }
      const idx = Number(row.dataset.index);
      if (!(p.selection && p.selection.has(idx))) selectIndex(p, idx);
      // Shift+右键：直接弹出系统菜单（含扩展动词），与资源管理器“显示更多选项”一致。
      if (e.shiftKey && isDesktop) {
        openSystemMenu(p, true);
        return;
      }
      showEntryMenu(p, e.clientX, e.clientY);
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
    for (const pane of panes.values()) {
      pane.thumbVisible = new Set();
      pane.dropZoneRows = [];
    }

    applySplitLayout(container);
    const sides = tab.right ? ["left", "right"] : ["left"];
    for (const side of sides) {
      const path = side === "right" ? tab.right : tab.left;
      const { root, p } = state.view === "miller" ? buildMiller(side) : buildPane(path, side);
      if (side === "right") container.appendChild(makeSplitter(container));
      root.dataset.path = path;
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
    b.appendChild(svgIcon(state.view === "miller" ? "single" : "split", 15));
    b.title = state.view === "miller" ? "切换到列表视图 (Ctrl+M)" : "切换到多列视图 (Ctrl+M)";
    b.setAttribute("aria-label", b.title);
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
    const mk = (icon, title, fn) => {
      const b = document.createElement("button");
      b.className = "btn";
      b.appendChild(svgIcon(icon, 15));
      b.title = title;
      b.setAttribute("aria-label", title);
      b.addEventListener("click", (e) => {
        e.stopPropagation();
        fn();
      });
      return b;
    };
    actions.append(
      mk("back", "后退 (Alt+←)", () => goBack()),
      mk("forward", "前进 (Alt+→)", () => goForward()),
      mk("up", "上一级 (Backspace)", () => navigate(parentOf(path))),
      mk("search", "搜索 (Ctrl+F)", () => openSearch(path)),
      mk("refresh", "刷新 (F5)", () => reloadPane(p)),
      mk("folder-plus", "新建文件夹 (Ctrl+Shift+N)", () => newFolder(p)),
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
      focusPane(side);
      if (e.ctrlKey || e.metaKey) {
        toggleSelection(p, idx);
        notify(p);
        return;
      }
      if (e.shiftKey) {
        extendSelection(p, idx);
        notify(p);
        return;
      }
      selectIndex(p, idx);
      if (entry && entry.kind === "dir") {
        navigate(joinPath(p.path, entry.name));
      } else {
        notify(p);
        ensureVisible(p);
      }
    });

    list.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      const row = e.target.closest(".row");
      if (!row) {
        showBlankMenu(p, e.clientX, e.clientY);
        return;
      }
      const idx = Number(row.dataset.index);
      if (!(p.selection && p.selection.has(idx))) selectIndex(p, idx);
      // Shift+右键：直接弹出系统菜单（含扩展动词），与资源管理器“显示更多选项”一致。
      if (e.shiftKey && isDesktop) {
        openSystemMenu(p, true);
        return;
      }
      showEntryMenu(p, e.clientX, e.clientY);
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
  function renderGridIn(p, els) {
    const { listEl, rowsEl, spacerEl } = els;
    const total = p.entries.length;
    const cols = Math.max(1, Math.floor(((listEl.clientWidth || 600) - 12) / TILE_W));
    p.gridCols = cols;
    rowsEl.classList.add("grid");
    rowsEl.style.setProperty("--gcols", String(cols));
    const lines = Math.ceil(total / cols);
    spacerEl.style.height = `${lines * TILE_H + 12}px`;
    if (total === 0) {
      rowsEl.style.transform = "translateY(0)";
      rowsEl.innerHTML = p.pumping ? '<div class="empty"><b>读取中…</b></div>' : '<div class="empty"><b>空文件夹</b></div>';
      return;
    }
    const viewH = listEl.clientHeight || 400;
    const firstLine = Math.max(0, Math.floor(listEl.scrollTop / TILE_H) - 1);
    const lastLine = Math.min(lines, firstLine + Math.ceil(viewH / TILE_H) + 3);
    const start = firstLine * cols;
    const end = Math.min(total, lastLine * cols);
    rowsEl.style.transform = `translateY(${firstLine * TILE_H}px)`;
    rowsEl.innerHTML = "";
    const frag = document.createDocumentFragment();
    for (let i = start; i < end; i += 1) frag.appendChild(makeRow(p, p.entries[i], i, true));
    rowsEl.appendChild(frag);
    pruneThumbRequests(p, start, end);
    updateDropZones(p, start, end);
    maybeLoadMore(p, end, total);
  }

  function renderRowsIn(p, els) {
    const { listEl, rowsEl, spacerEl } = els;
    if (!listEl) return;
    if (els.side && viewModeOf(els.side) === "grid" && state.view !== "miller") return renderGridIn(p, els);
    rowsEl.classList.remove("grid");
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
      pruneThumbRequests(p, 0, 0);
      updateDropZones(p, 0, 0);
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
    pruneThumbRequests(p, start, end);
    updateDropZones(p, start, end);

    // 滚到接近已载入末尾时继续加载下一页。
    maybeLoadMore(p, end, total);
  }

  /** 数据变化后通知所有已注册的视图刷新。 */
  function markBusy(p, on) {
    for (const el of document.querySelectorAll(".pane")) {
      if (el.dataset.path === p.path) el.classList.toggle("busy", on);
    }
  }

  function notify(p) {
    if (p.pumping) {
      if (!p.busyTimer) {
        p.busyTimer = setTimeout(() => {
          p.busyTimer = null;
          if (p.pumping) markBusy(p, true);
        }, 300);
      }
    } else {
      if (p.busyTimer) clearTimeout(p.busyTimer);
      p.busyTimer = null;
      markBusy(p, false);
    }
    for (const view of p.views) view();
    if (p.filter) updateQuickFilterBar(p);
    renderStatus();
  }

  /** 可以出缩略图的扩展名（其余用类型徽标）。 */
  const THUMB_EXTS = new Set([
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "ico", "tif", "tiff", "avif",
    "mp4", "mkv", "mov", "webm", "pdf",
  ]);
  const thumbCache = new Map();
  const thumbRequests = new Map();
  let thumbTokenSeq = 0;
  let thumbActive = 0;

  function isThumbPath(p, entry) {
    if (!entry || entry.kind !== "file") return false;
    const ext = (entry.name.split(".").pop() || "").toLowerCase();
    return THUMB_EXTS.has(ext);
  }

  function pruneThumbRequests(p, start, end) {
    const visible = new Set();
    for (let i = start; i < end; i += 1) {
      const entry = p.entries[i];
      if (isThumbPath(p, entry)) {
        visible.add(joinPath(p.path, entry.name).toLowerCase());
      }
    }
    p.thumbVisible = visible;
    const union = new Set();
    for (const pane of panes.values()) {
      if (pane.thumbVisible) {
        for (const key of pane.thumbVisible) union.add(key);
      }
    }
    for (const [key, request] of thumbRequests) {
      // 网格缩略图的键带尺寸后缀（路径|128），按路径部分判断是否仍可见
      if (!union.has(key.split("|")[0])) {
        if (request.promise) apiThumbnailCancel(request.token).catch(() => {});
        thumbRequests.delete(key);
      }
    }
  }

  let dropZoneTimer = null;

  /** 把当前可见文件夹行的屏幕矩形发给后端，拖入时用于命中文件夹行。 */
  function updateDropZones(p, start, end) {
    const zones = [];
    const dpr = window.devicePixelRatio || 1;
    const rowsEl =
      p.rowsEl ||
      (p.primaryListEl ? p.primaryListEl.querySelector(".rows") : null);
    if (rowsEl) {
      for (let i = start; i < end; i += 1) {
        const entry = p.entries[i];
        if (!entry || entry.kind !== "dir") continue;
        const row = rowsEl.querySelector(`[data-index="${i}"]`);
        if (!row) continue;
        const rect = row.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) continue;
        zones.push({
          path: joinPath(p.path, entry.name),
          left: rect.left * dpr,
          top: rect.top * dpr,
          right: rect.right * dpr,
          bottom: rect.bottom * dpr,
        });
      }
    }
    p.dropZoneRows = zones;
    if (dropZoneTimer) clearTimeout(dropZoneTimer);
    dropZoneTimer = setTimeout(() => {
      const all = [];
      for (const pane of panes.values()) {
        if (pane.dropZoneRows) all.push(...pane.dropZoneRows);
      }
      apiSetDropZones(all).catch(() => {});
    }, 120);
  }

  async function loadRowThumbnail(img, path, fallback, size = 40) {
    const key = size === 40 ? path.toLowerCase() : `${path.toLowerCase()}|${size}`;
    const cached = thumbCache.get(key);
    if (cached) {
      img.src = cached;
      return;
    }
    let request = thumbRequests.get(key);
    if (!request) {
      request = { token: ++thumbTokenSeq, promise: null };
      request.promise = apiThumbnail(path, size, request.token).catch(() => null);
      thumbRequests.set(key, request);
    }
    const current = request;
    while (thumbActive >= 4) {
      await new Promise((r) => setTimeout(r, 50));
    }
    thumbActive += 1;
    try {
      const url = await current.promise;
      // 滚出视图或目录已切换：结果丢弃。
      if (thumbRequests.get(key) !== current) return;
      thumbRequests.delete(key);
      if (url) {
        thumbCache.set(key, url);
        if (thumbCache.size > 400) {
          thumbCache.delete(thumbCache.keys().next().value);
        }
        img.src = url;
      } else if (fallback) {
        img.replaceWith(fallback());
      }
    } catch {
      if (thumbRequests.get(key) === current) thumbRequests.delete(key);
      if (fallback) img.replaceWith(fallback());
    } finally {
      thumbActive -= 1;
    }
  }

  // ---------------- 列：顺序、宽度、显示（全局，存 localStorage） ----------------

  const COLUMN_DEFS = {
    name: { label: "名称", sort: "name", align: "left", w: 340, min: 140 },
    mtime: { label: "修改时间", sort: "mtime", align: "left", w: 140, min: 96 },
    type: { label: "类型", sort: "ext", align: "left", w: 96, min: 48 },
    size: { label: "大小", sort: "size", align: "right", w: 90, min: 56 },
  };
  const COLS_KEY = "ae.cols";
  const DEFAULT_COLS = { order: ["name", "mtime", "type", "size"], w: {}, hidden: [] };

  function loadCols() {
    try {
      const v = JSON.parse(localStorage.getItem(COLS_KEY) || "null");
      if (v && Array.isArray(v.order)) {
        const order = v.order.filter((k) => COLUMN_DEFS[k]);
        for (const k of Object.keys(COLUMN_DEFS)) if (!order.includes(k)) order.push(k);
        return { order, w: v.w || {}, hidden: (v.hidden || []).filter((k) => k !== "name") };
      }
    } catch {
      /* 读不到就用默认 */
    }
    return JSON.parse(JSON.stringify(DEFAULT_COLS));
  }

  const cols = loadCols();

  function saveCols() {
    try {
      localStorage.setItem(COLS_KEY, JSON.stringify(cols));
    } catch {
      /* 隐私模式忽略 */
    }
  }

  function visibleCols() {
    return cols.order.filter((k) => !cols.hidden.includes(k));
  }

  function colWidth(k) {
    const d = COLUMN_DEFS[k];
    return Math.max(d.min || 40, cols.w[k] || d.w || 100);
  }

  function applyCols() {
    // 各列从左紧挨着排（与资源管理器一致），名称列空间不足时可收缩到最小宽度，最右留白。
    const tpl = ["var(--icon-col)"]
      .concat(visibleCols().map((k) => (k === "name" ? `minmax(${COLUMN_DEFS.name.min}px, ${colWidth(k)}px)` : `${colWidth(k)}px`)))
      .concat(["minmax(0, 1fr)"])
      .join(" ");
    document.documentElement.style.setProperty("--cols", tpl);
  }

  function typeLabel(entry) {
    if (entry.kind === "dir") return "文件夹";
    const i = entry.name.lastIndexOf(".");
    return i > 0 ? `${entry.name.slice(i + 1).toUpperCase()} 文件` : "文件";
  }

  // ---------------- 文件夹大小（后台排队计算可见子文件夹） ----------------

  const dirSizeCache = new Map(); // 小写路径 → {bytes, partial} | "pending"
  const dirSizeQueue = [];
  const dirSizeActive = new Map(); // token → path
  let dirSizeToken = 1;

  function dirSizesEnabled() {
    try {
      return localStorage.getItem("ae.dirsize") !== "0";
    } catch {
      return true;
    }
  }

  function wantDirSize(full) {
    if (!isDesktop || !dirSizesEnabled()) return;
    if (/^\\\\/.test(full) || /\.(zip|7z|rar|tar|gz|tgz|bz2|xz|cab|iso)!/i.test(full)) return; // 网络路径、压缩包内不算
    const key = full.toLowerCase();
    if (dirSizeCache.has(key)) return;
    dirSizeCache.set(key, "pending");
    dirSizeQueue.push(full);
    pumpDirSizes();
  }

  function pumpDirSizes() {
    while (dirSizeActive.size < 2 && dirSizeQueue.length) {
      const path = dirSizeQueue.shift();
      const token = dirSizeToken++;
      dirSizeActive.set(token, path);
      invoke("dir_size", { path, token })
        .then((r) => dirSizeCache.set(path.toLowerCase(), r))
        .catch(() => dirSizeCache.delete(path.toLowerCase()))
        .finally(() => {
          dirSizeActive.delete(token);
          scheduleDirSizeRender();
          pumpDirSizes();
        });
    }
  }

  let dirSizeRenderTimer = null;
  function scheduleDirSizeRender() {
    if (dirSizeRenderTimer) return;
    dirSizeRenderTimer = setTimeout(() => {
      dirSizeRenderTimer = null;
      for (const pane of panes.values()) if (pane.viewEls) renderRows(pane);
    }, 150);
  }

  /** 切换文件夹：丢掉排队中的、取消正在算的（结果缓存保留）。 */
  function cancelDirSizes() {
    for (const path of dirSizeQueue) dirSizeCache.delete(path.toLowerCase());
    dirSizeQueue.length = 0;
    const tokens = [...dirSizeActive.keys()];
    if (tokens.length && isDesktop) invoke("dir_size_cancel", { tokens }).catch(() => {});
    for (const path of dirSizeActive.values()) dirSizeCache.delete(path.toLowerCase());
  }

  function cellFor(k, entry, p) {
    const el = document.createElement("span");
    el.className = k;
    if (k === "name") {
      el.textContent = entry.name;
      el.title = entry.name;
      const tag = p && p.path ? tagOf(joinPath(p.path, entry.name)) : "";
      if (tag) {
        const dot = document.createElement("i");
        dot.className = `tag-dot tag-${tag}`;
        el.prepend(dot);
      }
    } else if (k === "mtime") {
      el.textContent = fmtTime(entry.mtimeMs);
      // 按修改时间上色：1 小时内 / 今天 / 一周内，越新越醒目（一眼看出刚改过的文件）。
      const age = Date.now() - (entry.mtimeMs || 0);
      if (entry.mtimeMs && age < 3600e3) el.classList.add("age-hour");
      else if (entry.mtimeMs && age < 86400e3) el.classList.add("age-day");
    } else if (k === "size") {
      el.textContent = entry.kind === "dir" ? "" : fmtSize(entry.size);
      if (entry.kind === "dir" && p && p.path && dirSizesEnabled() && isDesktop) {
        const full = joinPath(p.path, entry.name);
        const v = dirSizeCache.get(full.toLowerCase());
        if (v && v !== "pending") {
          el.textContent = (v.partial ? "≥ " : "") + fmtSize(v.bytes);
          el.title = `${v.files.toLocaleString()} 个文件，${v.dirs.toLocaleString()} 个子文件夹${v.partial ? "（未统计完：超时、取消或无权限）" : ""}`;
          el.classList.add("dir-size");
        } else {
          el.textContent = "…";
          el.classList.add("dir-size", "pending");
          if (!v) wantDirSize(full);
        }
      }
      if (entry.kind !== "dir" && entry.size != null) el.title = `${entry.size.toLocaleString()} 字节`;
    } else if (k === "type") {
      el.textContent = typeLabel(entry);
    }
    return el;
  }

  /** 生成列头：每列一个格子（排序按钮 + 拖动改宽的分隔条），支持拖动列头调整顺序。 */
  function buildColhead(head, p, root) {
    head.innerHTML = "";
    head.appendChild(document.createElement("span"));
    const vis = visibleCols();
    vis.forEach((k) => {
      const d = COLUMN_DEFS[k];
      const cell = document.createElement("div");
      cell.className = `colcell align-${d.align}`;
      cell.dataset.col = k;
      const btn = document.createElement("button");
      btn.dataset.sort = d.sort;
      btn.dataset.label = d.label;
      btn.textContent = d.label;
      btn.title = "点击排序 · 拖动调整顺序 · 右键显示/隐藏列";
      cell.appendChild(btn);
      {
        // 每列右边缘一个分隔条：向右拖变宽（与资源管理器相同）。
        const grip = document.createElement("span");
        grip.className = "col-grip right";
        grip.title = "拖动调整列宽 · 双击恢复默认";
        grip.addEventListener("pointerdown", (e) => startColResize(e, k, 1));
        grip.addEventListener("dblclick", (e) => {
          e.stopPropagation();
          delete cols.w[k];
          saveCols();
          applyCols();
        });
        cell.appendChild(grip);
      }
      btn.addEventListener("pointerdown", (e) => startColMove(e, k, head, p, root));
      head.appendChild(cell);
    });
    updateColhead(p, root);
  }

  function startColResize(e, k, dir) {
    e.preventDefault();
    e.stopPropagation();
    const x0 = e.clientX;
    const w0 = colWidth(k);
    const grip = e.currentTarget;
    grip.setPointerCapture(e.pointerId);
    document.body.classList.add("col-resizing");
    const move = (ev) => {
      cols.w[k] = Math.max(COLUMN_DEFS[k].min || 40, Math.min(1200, Math.round(w0 + dir * (ev.clientX - x0))));
      applyCols();
    };
    const up = () => {
      grip.removeEventListener("pointermove", move);
      grip.removeEventListener("pointerup", up);
      grip.removeEventListener("pointercancel", up);
      document.body.classList.remove("col-resizing");
      saveCols();
    };
    grip.addEventListener("pointermove", move);
    grip.addEventListener("pointerup", up);
    grip.addEventListener("pointercancel", up);
  }

  // 拖动列头：移动超过 6px 进入重排，松手按落点插入；没移动就是普通点击（排序）。
  function startColMove(e, k, head, p, root) {
    if (e.button !== 0) return;
    const x0 = e.clientX;
    let moving = false;
    let marker = null;
    const btn = e.currentTarget;
    btn.setPointerCapture(e.pointerId);
    const cells = () => [...head.querySelectorAll(".colcell")];
    const targetIndex = (x) => {
      const list = cells();
      for (let i = 0; i < list.length; i++) {
        const r = list[i].getBoundingClientRect();
        if (x < r.left + r.width / 2) return i;
      }
      return list.length;
    };
    const move = (ev) => {
      if (!moving && Math.abs(ev.clientX - x0) < 6) return;
      if (!moving) {
        moving = true;
        btn.closest(".colcell").classList.add("dragging");
        marker = document.createElement("div");
        marker.className = "col-drop-marker";
        head.appendChild(marker);
      }
      const list = cells();
      const idx = targetIndex(ev.clientX);
      const hr = head.getBoundingClientRect();
      const ref = list[Math.min(idx, list.length - 1)].getBoundingClientRect();
      const x = idx >= list.length ? ref.right : ref.left;
      marker.style.left = `${x - hr.left - 1}px`;
    };
    const up = (ev) => {
      btn.removeEventListener("pointermove", move);
      btn.removeEventListener("pointerup", up);
      btn.removeEventListener("pointercancel", up);
      if (!moving) return; // 普通点击交给 click 排序
      btn.dataset.dragged = "1";
      setTimeout(() => delete btn.dataset.dragged, 0);
      const vis = visibleCols();
      let to = targetIndex(ev.clientX);
      const from = vis.indexOf(k);
      if (to > from) to -= 1;
      if (to !== from) {
        vis.splice(from, 1);
        vis.splice(to, 0, k);
        // 隐藏的列保持在原相对位置之后
        cols.order = vis.concat(cols.order.filter((c) => !vis.includes(c)));
        saveCols();
        applyCols();
        rebuildAllColheads();
        renderAll();
      } else {
        rebuildAllColheads();
      }
    };
    btn.addEventListener("pointermove", move);
    btn.addEventListener("pointerup", up);
    btn.addEventListener("pointercancel", up);
  }

  function rebuildAllColheads() {
    for (const pane of panes.values()) {
      if (pane.root) {
        const head = pane.root.querySelector(".colhead");
        if (head) buildColhead(head, pane, pane.root);
      }
    }
  }

  function showColMenu(x, y) {
    const items = Object.keys(COLUMN_DEFS)
      .filter((k) => k !== "name")
      .map((k) => ({
        label: `${cols.hidden.includes(k) ? "　" : "✓ "}${COLUMN_DEFS[k].label}`,
        action: () => {
          cols.hidden = cols.hidden.includes(k) ? cols.hidden.filter((c) => c !== k) : cols.hidden.concat(k);
          saveCols();
          applyCols();
          rebuildAllColheads();
          renderAll();
        },
      }));
    showContextMenu(x, y, items.concat([
      { separator: true },
      {
        label: "恢复默认列（顺序、宽度、显示）",
        action: () => {
          Object.assign(cols, JSON.parse(JSON.stringify(DEFAULT_COLS)));
          saveCols();
          applyCols();
          rebuildAllColheads();
          renderAll();
        },
      },
    ]));
  }

  function makeRow(p, entry, index, tile = false) {
    const row = document.createElement("div");
    const selected = p.selection && p.selection.size
      ? p.selection.has(index)
      : index === p.selected;
    row.className =
      "row" +
      (selected ? " selected" : "") +
      (entry.hidden ? " hidden-entry" : "");
    row.dataset.index = String(index);
    row.dataset.kind = entry.kind;

    const ext = (entry.name.split(".").pop() || "").toLowerCase();
    let ico;
    if (tile) {
      // 网格磁贴：大缩略图（图片/视频/PDF 走系统缩略图）或放大的类型徽标 + 两行文件名
      row.classList.add("tile");
      const box = document.createElement("div");
      box.className = "tile-thumb";
      const full = joinPath(p.path, entry.name);
      if (entry.kind === "file" && THUMB_EXTS.has(ext) && !inArchive(p.path)) {
        const img = document.createElement("img");
        img.alt = "";
        img.draggable = false;
        const cached = thumbCache.get(`${full.toLowerCase()}|128`);
        if (cached) img.src = cached;
        else
          loadRowThumbnail(img, full, () => {
            box.classList.add("is-icon");
            return makeIcon(entry);
          }, 128);
        box.appendChild(img);
      } else {
        box.appendChild(makeIcon(entry));
        box.classList.add("is-icon");
      }
      const name = cellFor("name", entry, p);
      name.classList.add("tile-name");
      const meta = document.createElement("span");
      meta.className = "tile-meta";
      meta.textContent = entry.kind === "dir" ? "文件夹" : fmtSize(entry.size);
      row.append(box, name, meta);
    } else if (entry.kind === "file" && THUMB_EXTS.has(ext)) {
      const img = document.createElement("img");
      img.className = "row-thumb";
      img.alt = "";
      img.draggable = false;
      const full = joinPath(p.path, entry.name);
      const cached = thumbCache.get(full.toLowerCase());
      if (cached) img.src = cached;
      else loadRowThumbnail(img, full, () => makeIcon(entry));
      ico = img;
    } else {
      ico = makeIcon(entry);
    }

    if (!tile) {
      // 多列视图固定“名称 + 大小”布局；列表视图按用户的列顺序与显示设置。
      const order = state.view === "miller" ? ["name", "mtime", "size"] : visibleCols();
      row.append(ico, ...order.map((k) => cellFor(k, entry, p)));
    }

    if (isDesktop) {
      // 交给原生 OLE 拖拽：WebView 自己的 HTML5 拖拽会与 Explorer 不兼容。
      row.draggable = true;
      row.addEventListener("dragstart", (ev) => {
        ev.preventDefault();
        const entries = p.selection && p.selection.size
          ? selectedEntries(p)
          : [entry];
        apiDragStart(
          entries.map((e) => joinPath(p.path, e.name)),
          ev.shiftKey
        ).catch((err) => {
          flash(`发起拖拽失败：${err && err.message ? err.message : err}`);
        });
      });
    }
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
    const entries = selectedEntries(p);
    const sel = entries.length === 1 ? entries[0] : selectedEntry(p);
    const clipCount = clipboard.paths.length || (clipboard.path ? 1 : 0);
    const clip = clipCount
      ? `<span class="seg muted">剪贴板 ${clipCount} 项 · ${
          clipboard.mode === "move" ? "移动" : "复制"
        }</span>`
      : "";
    bar.innerHTML = `
      <span class="seg">${p.total == null ? "—" : p.total} 项</span>
      <span class="seg muted">${
        entries.length > 1
          ? `已选 ${entries.length} 项`
          : sel
            ? escapeHtml(sel.name)
            : "未选择"
      }</span>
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
        filter: p.filter || "",
      });
      // 快速切换目录/刷新后，迟到的旧结果必须丢弃，不能覆盖当前目录。
      if (seq !== (p.loadSeq || 0)) {
        p.pumping = false;
        return;
      }
      p.entries.push(...page.entries.filter((e) => state.showHidden || !e.hidden));
      if (
        state.pendingSelect &&
        p.path.toLowerCase() === state.pendingSelect.parent.toLowerCase()
      ) {
        const idx = p.entries.findIndex(
          (e) => e.name.toLowerCase() === state.pendingSelect.name.toLowerCase()
        );
        if (idx >= 0) {
          p.selected = idx;
          p.selection = new Set([idx]);
          p.anchor = idx;
          state.pendingSelect = null;
        }
      }
      p.total = page.total ?? p.entries.length;
      p.truncated = Boolean(page.truncated) || p.entries.length >= MAX_LOADED;
      p.cursor = page.next;
      p.done = page.next == null || p.truncated;
    } catch (err) {
      p.error = String(err && err.message ? err.message : err);
      if (/路径不存在/.test(p.error) && !p.entries.length && !inArchive(p.path)) {
        const up = parentOf(p.path);
        const missing = p.path;
        if (up && up !== missing) {
          setTimeout(() => {
            for (const side of ["left", "right"]) {
              const t = currentTab();
              if ((side === "left" ? t.left : t.right) === missing) {
                if (side === "left") t.left = up;
                else t.right = up;
              }
            }
            p.error = null;
            p.done = false;
            flash(`文件夹不存在：${missing} · 已转到上级`);
            renderAll();
          }, 0);
        }
      }
    }
    p.pumping = false;

    // 刷新后尽量保住原来的选中项（按名字匹配）。
    if (p.reselectName) {
      const idx = p.entries.findIndex((e) => e.name === p.reselectName);
      p.reselectName = null;
      if (idx >= 0) {
        p.selected = idx;
        p.selection = new Set([idx]);
      }
    }
    // 多列视图里进入新目录时，自动选中第一项（与资源管理器一致）
    if (p.autoSelect && p.selected < 0 && p.entries.length) {
      p.selected = 0;
      p.selection = new Set([0]);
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
    p.selection = new Set();
    p.anchor = -1;
    // 保留滚动位置：刷新/排序后视野不应该跳回顶部。
    pump(p);
  }

  function selectIndex(p, index) {
    p.selected = index;
    p.selection = new Set(index >= 0 ? [index] : []);
    p.anchor = index;
    notify(p);
    ensureVisible(p);
    if (previewOpen) {
      const e = p.selected >= 0 ? p.entries[p.selected] : null;
      if (e && e.kind === "file") openPreviewEntry(e);
      else closePreview();
    }
  }

  function toggleSelection(p, index) {
    if (!p.selection) p.selection = new Set();
    if (p.selection.has(index)) p.selection.delete(index);
    else p.selection.add(index);
    if (!p.selection.size) {
      p.selected = -1;
      p.anchor = -1;
    } else {
      p.selected = index;
      p.anchor = index;
    }
  }

  function extendSelection(p, index) {
    if (p.anchor == null || p.anchor < 0) {
      p.anchor = p.selected >= 0 ? p.selected : index;
    }
    const start = Math.min(p.anchor, index);
    const end = Math.max(p.anchor, index);
    p.selection = new Set();
    for (let i = start; i <= end; i += 1) p.selection.add(i);
    p.selected = index;
  }

  function selectAll(p) {
    if (!p.entries.length) return;
    p.selection = new Set(p.entries.map((_, i) => i));
    p.selected = p.entries.length - 1;
    p.anchor = 0;
    notify(p);
  }

  function ensureVisible(p) {
    const list = p.primaryListEl;
    if (!list || p.selected < 0) return;
    const grid = list.querySelector(".rows.grid") && p.gridCols;
    const h = grid ? TILE_H : ROW_H;
    const top = grid ? Math.floor(p.selected / p.gridCols) * TILE_H : p.selected * ROW_H;
    if (top < list.scrollTop) list.scrollTop = top;
    else if (top + h > list.scrollTop + list.clientHeight) {
      list.scrollTop = top + h - list.clientHeight;
    }
  }

  const ARCHIVE_RE = /\.(zip|7z|rar|tar|gz|tgz|bz2|tbz2|xz|txz|cab|iso|jar)$/i;

  /** 是否在压缩包内（虚拟路径 `x.zip!\...`）。 */
  function inArchive(path) {
    return /\.(zip|7z|rar|tar|gz|tgz|bz2|tbz2|xz|txz|cab|iso|jar)!(\\|$)/i.test(path || "");
  }

  function archiveReadonly(p) {
    if (!inArchive(p.path)) return false;
    flash("压缩包内只读：先“解压”再操作");
    return true;
  }

  async function extractArchive(path, mode) {
    if (!isDesktop) return flash("浏览器预览模式不能解压");
    flash("正在解压…");
    try {
      const dest = await invoke("archive_extract", { path, mode });
      flash(`已解压到 ${dest}`);
      reloadPane(getPane(activePath()));
    } catch (err) {
      flash(`解压失败：${err && err.message ? err.message : err}`);
    }
  }

  async function extractItems(p) {
    if (!isDesktop) return flash("浏览器预览模式不能解压");
    flash("正在解压选中项…");
    try {
      const dest = await invoke("archive_extract_items", { paths: selectedPaths(p), dest: null });
      flash(`已解压到 ${dest}`);
    } catch (err) {
      flash(`解压失败：${err && err.message ? err.message : err}`);
    }
  }

  function openEntry(p, entry) {
    if (!entry) return;
    const full = joinPath(p.path, entry.name);
    if (entry.kind === "dir") {
      navigate(full);
    } else if (inArchive(p.path)) {
      // 包内文件：解压到缓存后用默认程序打开
      if (!isDesktop) return flash("浏览器预览模式不能打开包内文件");
      invoke("archive_open", { path: full }).catch((err) =>
        flash(`打开失败：${err && err.message ? err.message : err}`)
      );
    } else if (ARCHIVE_RE.test(entry.name)) {
      // 像文件夹一样进入压缩包（OneCommander / 资源管理器同款）；嵌套压缩包按普通文件处理
      navigate(full + "!");
    } else {
      apiOpenPath(joinPath(p.path, entry.name)).catch((err) => {
        flash(`打开失败：${err && err.message ? err.message : err}`);
      });
    }
  }

  // ---------------- 每栏视图：列表 / 缩略图网格 ----------------
  const TILE_W = 124;
  const TILE_H = 138;

  function viewModeOf(side) {
    const t = currentTab();
    return (t.views && t.views[side]) || "list";
  }

  function toggleGridView(side = activeSide()) {
    if (state.view === "miller") {
      flash("多列视图下没有缩略图网格，先按 Ctrl+M 切回列表");
      return;
    }
    const t = currentTab();
    t.views = t.views || {};
    t.views[side] = viewModeOf(side) === "grid" ? "list" : "grid";
    renderAll();
  }

  function activeSide() {
    const t = currentTab();
    return t.active === "right" && t.right ? "right" : "left";
  }

  /** 每个标签页的每一栏各有一条前进/后退历史（Grids / RustyFiles 同款）。 */
  function navOf(tab, side) {
    tab.nav = tab.nav || {};
    if (!tab.nav[side]) {
      const start = side === "right" ? tab.right : tab.left;
      tab.nav[side] = { stack: start ? [start] : [], index: start ? 0 : -1 };
    }
    return tab.nav[side];
  }

  function recordNavigation(path, side = activeSide()) {
    if (!path) return;
    const n = navOf(currentTab(), side);
    if (n.index >= 0 && n.stack[n.index] === path) return;
    n.stack = n.stack.slice(0, n.index + 1);
    n.stack.push(path);
    if (n.stack.length > 100) n.stack.shift();
    n.index = n.stack.length - 1;
  }

  function goBack() {
    const n = navOf(currentTab(), activeSide());
    if (n.index <= 0) return;
    n.index -= 1;
    navigate(n.stack[n.index], false);
  }

  function goForward() {
    const n = navOf(currentTab(), activeSide());
    if (n.index >= n.stack.length - 1) return;
    n.index += 1;
    navigate(n.stack[n.index], false);
  }

  function navigate(path, record = true) {
    cancelDirSizes();
    const leaving = panes.get(activePath());
    if (leaving && leaving.filter && leaving.path !== path) {
      leaving.filter = "";
      resetPaneData(leaving);
    }
    if (!path) return;
    closePreview();
    if (
      state.pendingSelect &&
      path.toLowerCase() !== state.pendingSelect.parent.toLowerCase()
    ) {
      state.pendingSelect = null;
    }
    if (record) recordNavigation(path);
    recordLocalHistory(path);
    const before = activePath();
    const changed = path !== before;
    setActivePath(path);
    syncOtherPane(before, path);
    if (state.view === "miller" && changed) {
      const target = getPane(path);
      if (target.selected < 0) target.autoSelect = true;
    }
    renderAll();
  }

  // ---------------- 双栏操作 ----------------

  function otherSide() {
    return activeSide() === "right" ? "left" : "right";
  }

  function otherPath() {
    const t = currentTab();
    if (!t.right) return null;
    return activeSide() === "right" ? t.left : t.right;
  }

  function setSidePath(side, path) {
    const t = currentTab();
    if (side === "right") t.right = path;
    else t.left = path;
    recordNavigation(path, side);
  }

  /** 两栏同步导航：进入同名子文件夹、返回上级时另一栏跟着走；另一栏没有同名文件夹就不动。 */
  function syncOtherPane(from, to) {
    const t = currentTab();
    if (!t.right || !t.sync || !from || from === to) return;
    const side = otherSide();
    const other = otherPath();
    if (parentOf(to).toLowerCase() === from.toLowerCase()) {
      const name = baseName(to);
      const op = panes.get(other);
      const hit = op && op.entries.find((e) => e.kind === "dir" && e.name.toLowerCase() === name.toLowerCase());
      if (hit) setSidePath(side, joinPath(other, hit.name));
      else flash(`同步导航：另一栏没有「${name}」，保持不动`);
    } else if (parentOf(from).toLowerCase() === to.toLowerCase()) {
      const up = parentOf(other);
      if (up && up !== other) setSidePath(side, up);
    }
  }

  function toggleSync() {
    const t = currentTab();
    if (!t.right) {
      flash("先按 Ctrl+\\ 打开双栏");
      return;
    }
    t.sync = !t.sync;
    flash(t.sync ? "同步导航已开启：进入同名子文件夹 / 返回上级时两栏一起走" : "同步导航已关闭");
    renderAll();
  }

  /** 交换两栏（连同各自历史）。 */
  function swapPanes() {
    const t = currentTab();
    if (!t.right) return flash("先按 Ctrl+\\ 打开双栏");
    [t.left, t.right] = [t.right, t.left];
    if (t.nav) [t.nav.left, t.nav.right] = [t.nav.right, t.nav.left];
    renderAll();
    flash("已交换两栏");
  }

  /** 在另一栏打开：选中的是文件夹就打开它，否则打开当前文件夹。没开双栏时自动打开。 */
  function openInOtherPane() {
    const t = currentTab();
    const p = getPane(activePath());
    const sel = selectedEntries(p);
    const target = sel.length === 1 && sel[0].kind === "dir" ? joinPath(p.path, sel[0].name) : p.path;
    if (!t.right) {
      t.right = target;
      t.active = "left";
      if (t.nav) delete t.nav.right;
    } else {
      setSidePath(otherSide(), target);
    }
    renderAll();
  }

  /** 跨栏复制 / 移动（Shift+F5 / Shift+F6，RustyFiles 同款），走传输引擎与冲突策略。 */
  async function transferToOtherPane(mode) {
    const t = currentTab();
    if (!t.right) return flash("先按 Ctrl+\\ 打开双栏，再复制 / 移动到另一栏");
    const p = getPane(activePath());
    const dst = otherPath();
    const paths = selectedPaths(p);
    if (!paths.length) return flash("先选中要" + (mode === "move" ? "移动" : "复制") + "的项目");
    if (inArchive(dst)) return flash("另一栏在压缩包内（只读），不能放入");
    if (inArchive(p.path)) {
      if (mode === "move") return flash("压缩包内只读：只能解压（复制）出来");
      if (!isDesktop) return flash("浏览器预览模式不能解压");
      try {
        await invoke("archive_extract_items", { paths, dest: dst });
        flash(`已解压 ${paths.length} 项到另一栏`);
        reloadPane(getPane(dst));
      } catch (err) {
        flash(`解压失败：${err && err.message ? err.message : err}`);
      }
      return;
    }
    const policy = state.prefs.dropPolicy && state.prefs.dropPolicy !== "ask" ? state.prefs.dropPolicy : "rename";
    try {
      await apiPaste(paths, dst, mode, policy);
      showTransfers();
      flash(`${mode === "move" ? "移动" : "复制"} ${paths.length} 项到另一栏：${dst}`);
    } catch (err) {
      flash(`${mode === "move" ? "移动" : "复制"}失败：${err && err.message ? err.message : err}`);
    }
  }

  /** 加载完整个目录（比较前需要全部条目）。 */
  async function loadAll(p) {
    let guard = 0;
    while (!p.done && !p.error && guard++ < 1000) {
      if (p.pumping) await new Promise((r) => setTimeout(r, 30));
      else await pump(p);
    }
  }

  /** 比较两栏（Shift+F2，Grids 同款）：两边都选中「只在本侧」或「本侧更新（>2 秒）」的文件，
   *  时间相同但大小不同的两边都选中；文件夹不参与。 */
  async function compareTwoPanes() {
    const t = currentTab();
    if (!t.right) return flash("先按 Ctrl+\\ 打开双栏");
    const L = getPane(t.left);
    const R = getPane(t.right);
    if (L === R) return flash("两栏是同一个文件夹，没什么可比的");
    flash("比较中…");
    await Promise.all([loadAll(L), loadAll(R)]);
    const files = (p) => {
      const m = new Map();
      p.entries.forEach((e, i) => e.kind === "file" && m.set(e.name.toLowerCase(), { e, i }));
      return m;
    };
    const a = files(L);
    const b = files(R);
    const pick = (mine, theirs) => {
      const sel = new Set();
      for (const [k, { e, i }] of mine) {
        const o = theirs.get(k);
        if (!o) sel.add(i);
        else {
          const dt = (e.mtimeMs || 0) - (o.e.mtimeMs || 0);
          if (dt > 2000 || (Math.abs(dt) <= 2000 && e.size !== o.e.size)) sel.add(i);
        }
      }
      return sel;
    };
    const sa = pick(a, b);
    const sb = pick(b, a);
    for (const [p, sel] of [[L, sa], [R, sb]]) {
      p.selection = sel;
      p.selected = sel.size ? Math.min(...sel) : -1;
      p.anchor = p.selected;
      notify(p);
    }
    flash(
      sa.size || sb.size
        ? `左侧 ${sa.size} 项、右侧 ${sb.size} 项不同或更新，已选中（Shift+F5 复制到另一栏即可同步）`
        : "两栏的文件一致（按名称、修改时间、大小比较）"
    );
  }

  function setSplitDir(dir) {
    state.splitDir = dir;
    saveSplit();
    renderAll();
  }

  function saveSplit() {
    try {
      localStorage.setItem("ae.split", JSON.stringify({ r: state.splitRatio, dir: state.splitDir }));
    } catch {
      /* ignore */
    }
  }

  function loadSplit() {
    try {
      const v = JSON.parse(localStorage.getItem("ae.split") || "null");
      if (v) {
        state.splitRatio = Math.min(0.85, Math.max(0.15, Number(v.r) || 0.5));
        state.splitDir = v.dir === "v" ? "v" : "h";
      }
    } catch {
      /* ignore */
    }
  }

  function applySplitLayout(container) {
    const r = state.splitRatio || 0.5;
    const tpl = `minmax(0, ${r}fr) 6px minmax(0, ${1 - r}fr)`;
    container.classList.toggle("vertical", state.splitDir === "v");
    if (!currentTab().right) {
      container.style.gridTemplateColumns = "";
      container.style.gridTemplateRows = "";
    } else if (state.splitDir === "v") {
      container.style.gridTemplateColumns = "1fr";
      container.style.gridTemplateRows = tpl;
    } else {
      container.style.gridTemplateRows = "1fr";
      container.style.gridTemplateColumns = tpl;
    }
  }

  function makeSplitter(container) {
    const el = document.createElement("div");
    el.className = "splitter";
    el.title = "拖动调整两栏比例 · 双击平分";
    el.addEventListener("pointerdown", (e) => {
      e.preventDefault();
      el.setPointerCapture(e.pointerId);
      el.classList.add("active");
      const rect = container.getBoundingClientRect();
      const move = (ev) => {
        const r = state.splitDir === "v" ? (ev.clientY - rect.top) / rect.height : (ev.clientX - rect.left) / rect.width;
        state.splitRatio = Math.min(0.85, Math.max(0.15, r));
        applySplitLayout(container);
      };
      const up = () => {
        el.classList.remove("active");
        el.removeEventListener("pointermove", move);
        el.removeEventListener("pointerup", up);
        saveSplit();
      };
      el.addEventListener("pointermove", move);
      el.addEventListener("pointerup", up);
    });
    el.addEventListener("dblclick", () => {
      state.splitRatio = 0.5;
      applySplitLayout(container);
      saveSplit();
    });
    return el;
  }

  const closedTabs = [];

  function reopenClosedTab() {
    const t = closedTabs.pop();
    if (!t) return flash("没有刚关闭的标签页");
    state.tabs.push(t);
    state.tabIndex = state.tabs.length - 1;
    renderAll();
  }

  function newTab(path) {
    state.tabs.push({ id: crypto.randomUUID(), left: path, right: null, active: "left" });
    state.tabIndex = state.tabs.length - 1;
    renderAll();
  }

  function closeTab(index) {
    if (state.tabs.length === 1) return;
    closedTabs.push(state.tabs[index]);
    if (closedTabs.length > 20) closedTabs.shift();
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
    if (archiveReadonly(p)) return;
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
    // 时间/大小列不再比文件名小两号：最多小 1px，保证看得清。
    s.setProperty("--meta-size", `${Math.max(settings.metaSize, settings.nameSize - 1)}px`);
    s.setProperty("--icon-col", `${Math.max(22, (settings.iconW || 18) + 4)}px`);
    applyCols();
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

  // ---------------- 设置页 ----------------
  // 左侧分组导航 + 右侧内容；外观类即时生效存 localStorage，行为/系统类存后端 prefs.json。

  async function apiSettings() {
    if (!isDesktop)
      return {
        version: "0.1.0", folderMode: "off", autostart: false, autostartStale: false, hotkey: "Ctrl+Alt+E", hotkeyActive: false, hotkeyError: "浏览器预览模式没有全局热键",
        mftLive: true, portable: false, configDir: "%APPDATA%\\AIExplorer", cacheDir: "%LOCALAPPDATA%\\AIExplorer",
        elevated: false, exe: "ai-explorer-desktop.exe",
      };
    return invoke("settings_get");
  }

  function settingsSection(card, nav, id, title) {
    const sec = document.createElement("section");
    sec.className = "settings-sec";
    sec.id = `set-${id}`;
    const h = document.createElement("h3");
    h.textContent = title;
    sec.appendChild(h);
    card.appendChild(sec);
    const link = document.createElement("button");
    link.className = "settings-nav-item";
    link.textContent = title;
    link.addEventListener("click", () => {
      sec.scrollIntoView({ block: "start", behavior: "smooth" });
      for (const x of nav.children) x.classList.toggle("active", x === link);
    });
    nav.appendChild(link);
    return sec;
  }

  function settingsLine(label, ...nodes) {
    const row = document.createElement("div");
    row.className = "settings-row";
    const name = document.createElement("span");
    name.textContent = label;
    const val = document.createElement("div");
    val.className = "settings-val";
    val.append(...nodes);
    row.append(name, val);
    return row;
  }

  function settingsNote(text) {
    const el = document.createElement("div");
    el.className = "settings-note";
    el.textContent = text;
    return el;
  }

  function settingsBtn(label, onClick) {
    const b = document.createElement("button");
    b.className = "btn-ghost";
    b.textContent = label;
    b.addEventListener("click", onClick);
    return b;
  }

  function settingsToggle(on, onChange) {
    const b = document.createElement("button");
    b.className = "switch" + (on ? " on" : "");
    b.setAttribute("role", "switch");
    b.setAttribute("aria-checked", on ? "true" : "false");
    b.addEventListener("click", () => {
      const next = !b.classList.contains("on");
      b.classList.toggle("on", next);
      b.setAttribute("aria-checked", next ? "true" : "false");
      onChange(next);
    });
    return b;
  }

  function codeText(text) {
    const c = document.createElement("code");
    c.className = "settings-code";
    c.textContent = text;
    c.title = text;
    return c;
  }

  // 按下组合键即录入：Ctrl/Alt/Shift/Win + 字母/数字/F1–F24/空格。
  function hotkeyRecorder(value, onDone) {
    const input = document.createElement("input");
    input.className = "settings-input mono";
    input.readOnly = true;
    input.value = value || "（已关闭）";
    input.title = "点击后按下组合键";
    input.addEventListener("focus", () => {
      input.dataset.prev = input.value;
      input.value = "按下组合键…";
    });
    input.addEventListener("blur", () => {
      if (input.value === "按下组合键…") input.value = input.dataset.prev || "";
    });
    input.addEventListener("keydown", (e) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        input.blur();
        return;
      }
      const mods = [];
      if (e.ctrlKey) mods.push("Ctrl");
      if (e.altKey) mods.push("Alt");
      if (e.shiftKey) mods.push("Shift");
      if (e.metaKey) mods.push("Win");
      let key = "";
      if (/^Key[A-Z]$/.test(e.code)) key = e.code.slice(3);
      else if (/^Digit[0-9]$/.test(e.code)) key = e.code.slice(5);
      else if (/^F([1-9]|1[0-9]|2[0-4])$/.test(e.key)) key = e.key;
      else if (e.code === "Space") key = "Space";
      else if (e.code === "Backquote") key = "`";
      if (!key || !mods.length) return; // 等待完整组合
      const spec = [...mods, key].join("+");
      input.value = spec;
      input.dataset.prev = spec;
      input.blur();
      onDone(spec);
    });
    return input;
  }

  async function buildSettingsPanel() {
    const card = $("#settings-card");
    if (!card) return;
    card.innerHTML = "";
    card.classList.add("settings-wide");

    const head = document.createElement("div");
    head.className = "settings-head";
    head.innerHTML = '<span class="settings-title">设置</span><span class="settings-sub">Ctrl+, 打开 · Esc 关闭 · 修改即时生效</span>';
    const close = document.createElement("button");
    close.className = "preview-close";
    close.textContent = "×";
    close.title = "关闭 (Esc)";
    close.addEventListener("click", closeSettings);
    head.appendChild(close);

    const nav = document.createElement("nav");
    nav.className = "settings-nav";
    const content = document.createElement("div");
    content.className = "settings-content";
    card.append(head, nav, content);

    let info;
    try {
      info = await apiSettings();
    } catch (err) {
      info = null;
      content.appendChild(settingsNote(`读取设置失败：${err && err.message ? err.message : err}`));
    }

    // ---- 外观 ----
    {
      const sec = settingsSection(content, nav, "look", "外观");
      const card = sec; // 复用原有外观行代码（它们 appendChild 到 card）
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

    }

    // ---- 文件操作 ----
    {
      const sec = settingsSection(content, nav, "files", "文件操作");
      const card = sec;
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

    card.appendChild(
        settingsRow(
          "拖入冲突",
          [
            ["ask", "询问（暂按重命名）"],
            ["overwrite", "覆盖"],
            ["skip", "跳过"],
            ["rename", "重命名"],
          ],
          state.prefs.dropPolicy || "rename",
          async (v) => {
            state.prefs.dropPolicy = v;
            if (isDesktop) {
              try {
                await invoke("set_drop_policy", { policy: v });
              } catch (err) {
                flash(`保存拖入策略失败：${err && err.message ? err.message : err}`);
              }
            }
          }
        )
      );

      sec.appendChild(
        settingsLine(
          "文件夹大小",
          settingsToggle(dirSizesEnabled(), (on) => {
            try {
              localStorage.setItem("ae.dirsize", on ? "1" : "0");
            } catch {
              /* ignore */
            }
            if (!on) cancelDirSizes();
            renderAll();
          }),
          settingsNote("后台逐个计算可见子文件夹的大小，单个最多 20 秒，超时显示“≥”；网络路径不计算")
        )
      );
      sec.appendChild(
        settingsLine(
          "隐藏文件",
          settingsToggle(state.showHidden, () => toggleHidden()),
          settingsNote("Ctrl+H")
        )
      );
      sec.appendChild(
        settingsLine(
          "删除",
          settingsNote("Delete 进系统回收站（可在资源管理器还原）· Shift+Delete 永久删除前确认 · Ctrl+Z 撤销上一步")
        )
      );
    }

    // ---- 搜索 ----
    {
      const sec = settingsSection(content, nav, "search", "搜索");
      const status = settingsNote("读取中…");
      sec.appendChild(settingsLine("全盘索引", status));
      apiMftStatus()
        .then((st) => {
          if (!st.drives.length) {
            status.textContent = `尚未建立 · 可用本地盘 ${st.available.join(" ") || "无"}`;
            return;
          }
          const n = st.drives.reduce((a, d) => a + d.count, 0);
          const synced = Math.min(...st.drives.map((d) => d.syncedAtMs || d.builtAtMs));
          status.textContent = `${st.drives.map((d) => d.root.replace("\\", "")).join(" ")} · ${n.toLocaleString()} 项 · 上次同步 ${fmtAge(synced)}`;
        })
        .catch((err) => (status.textContent = `不可用：${err && err.message ? err.message : err}`));
      sec.appendChild(
        settingsLine(
          "",
          settingsBtn("同步离线改动", () => { closeSettings(); openSearch(activePath(), "all"); buildMft("sync"); }),
          settingsBtn("完全重建", () => { closeSettings(); openSearch(activePath(), "all"); buildMft("full"); })
        )
      );
      sec.appendChild(
        settingsLine(
          "实时跟踪",
          settingsToggle(info ? info.mftLive : true, async (on) => {
            if (!isDesktop) return;
            try {
              await invoke("settings_set_mft_live", { on });
              flash(on ? "全盘索引实时跟踪已开启" : "已关闭实时跟踪（改用“同步”更新）");
            } catch (err) {
              flash(`保存失败：${err && err.message ? err.message : err}`);
            }
          }),
          settingsNote("监视已索引的盘，新建/改名/删除 1 秒内进索引；普通权限即可")
        )
      );
      sec.appendChild(
        settingsNote("同步与建立需要一次管理员授权（UAC）：只读 NTFS 主文件表和 USN 日志，主程序始终普通权限运行。")
      );
    }

    // ---- 系统集成 ----
    {
      const sec = settingsSection(content, nav, "system", "系统集成");
      const hkState = settingsNote("");
      const showHk = (st) => {
        if (!st) return;
        hkState.className = "settings-note" + (st.hotkeyError ? " bad" : "");
        hkState.textContent = st.hotkeyError
          ? st.hotkeyError
          : st.hotkeyActive
            ? `已生效：在任何程序中按 ${st.hotkey} 唤出本窗口`
            : "已关闭";
      };
      const setHk = async (spec) => {
        if (!isDesktop) {
          flash("浏览器预览模式没有全局热键");
          return;
        }
        try {
          const st = await invoke("settings_set_hotkey", { spec });
          showHk(st);
          if (!st.hotkeyError) flash(spec ? `全局热键已改为 ${spec}` : "全局热键已关闭");
        } catch (err) {
          hkState.className = "settings-note bad";
          hkState.textContent = err && err.message ? err.message : String(err);
        }
      };
      const rec = hotkeyRecorder(info ? info.hotkey : "Ctrl+Alt+E", setHk);
      sec.appendChild(
        settingsLine(
          "全局热键",
          rec,
          settingsBtn("恢复默认", () => { rec.value = "Ctrl+Alt+E"; setHk("Ctrl+Alt+E"); }),
          settingsBtn("关闭", () => { rec.value = "（已关闭）"; setHk(""); })
        )
      );
      sec.appendChild(settingsLine("", hkState));
      showHk(info);
      sec.appendChild(
        settingsRow(
          "打开文件夹",
          [
            ["off", "不接管（用资源管理器）"],
            ["menu", "仅右键菜单“用 AI Explorer 打开”"],
            ["default", "设为默认（双击文件夹用本程序）"],
          ],
          info ? info.folderMode : "off",
          async (mode) => {
            if (!isDesktop) {
              flash("浏览器预览模式不能修改打开方式");
              return;
            }
            try {
              await invoke("settings_set_folder_mode", { mode });
              flash(
                mode === "default"
                  ? "已设为默认：双击文件夹会用本程序打开（选“不接管”即可还原）"
                  : mode === "menu"
                    ? "已添加右键菜单项"
                    : "已还原为资源管理器"
              );
            } catch (err) {
              flash(`打开方式：${err && err.message ? err.message : err}`);
            }
          }
        )
      );
      sec.appendChild(
        settingsNote(
          "只写当前用户注册表，不需要管理员；控制面板、回收站等系统虚拟文件夹仍由资源管理器打开。程序移动位置后请重新选择一次。"
        )
      );
      const autoNote = settingsNote(
        info && info.autostartStale
          ? "启动项指向旧位置（程序被移动过），重新打开开关即可修正"
          : "登录 Windows 后在后台待命，不弹窗口；用全局热键唤出"
      );
      sec.appendChild(
        settingsLine(
          "开机启动",
          settingsToggle(info ? info.autostart : false, async (on) => {
            if (!isDesktop) {
              flash("浏览器预览模式不能设置开机启动");
              return;
            }
            try {
              await invoke("settings_set_autostart", { on });
              flash(on ? "已开启开机启动（后台待命）" : "已关闭开机启动");
            } catch (err) {
              flash(`开机启动：${err && err.message ? err.message : err}`);
            }
          }),
          autoNote
        )
      );
      sec.appendChild(
        settingsLine(
          "右键菜单",
          settingsNote("右键 → “更多选项（系统菜单）”，或 Shift+右键直达；系统菜单在隔离子进程中运行，第三方扩展崩溃不影响本窗口")
        )
      );
      sec.appendChild(settingsLine("命令面板", settingsNote("Ctrl+K / Ctrl+Shift+P：命令、收藏、最近、直接输入路径")));
    }

    // ---- 关于 ----
    {
      const sec = settingsSection(content, nav, "about", "关于");
      if (info) {
        sec.appendChild(settingsLine("版本", codeText(`AI Explorer ${info.version}`)));
        sec.appendChild(
          settingsLine(
            "运行模式",
            settingsNote(
              `${info.portable ? "便携模式（数据在程序旁 data\\）" : "安装模式（数据在用户目录）"} · ${info.elevated ? "管理员" : "普通权限"}`
            )
          )
        );
        sec.appendChild(
          settingsLine("配置目录", codeText(info.configDir), settingsBtn("打开", () => isDesktop && invoke("open_data_dir", { which: "config" }).catch(() => {})))
        );
        sec.appendChild(
          settingsLine("缓存目录", codeText(info.cacheDir), settingsBtn("打开", () => isDesktop && invoke("open_data_dir", { which: "cache" }).catch(() => {})))
        );
        sec.appendChild(settingsLine("程序", codeText(info.exe)));
        sec.appendChild(
          settingsNote("在程序同目录放一个名为 portable 的空文件即切换为便携模式（下次启动生效），所有数据随程序文件夹走。")
        );
      }
    }
    if (nav.firstChild) nav.firstChild.classList.add("active");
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
      if (r.provider) {
        $("#preview-meta").textContent = `${fmtSize(entry.size)} · ${fmtTime(
          entry.mtimeMs
        )} · 插件 ${r.provider}`;
      }
      const text = r.isBinary
        ? `二进制文件，暂不支持内置预览${
            r.provider ? `（插件 ${r.provider} 未返回内容）` : ""
          }。`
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

  const clipboard = { path: null, paths: [], mode: "copy", kind: "file" };

  function selectedEntry(p) {
    if (p.selected >= 0 && p.entries[p.selected]) return p.entries[p.selected];
    const first = selectedEntries(p)[0];
    return first || null;
  }

  function selectedEntries(p) {
    const fromSet =
      p.selection && p.selection.size
        ? [...p.selection].sort((a, b) => a - b)
        : p.selected >= 0
          ? [p.selected]
          : [];
    return fromSet.map((i) => p.entries[i]).filter(Boolean);
  }

  function selectedPaths(p) {
    return selectedEntries(p).map((e) => joinPath(p.path, e.name));
  }

  function fail(p, err) {
    p.error = String(err && err.message ? err.message : err);
    notify(p);
  }

  function setClipboardFromSelection(p, mode) {
    const entries = selectedEntries(p);
    if (!entries.length) return;
    const paths = entries.map((e) => joinPath(p.path, e.name));
    clipboard.path = paths[0];
    clipboard.paths = paths;
    clipboard.mode = mode;
    clipboard.kind = entries[0].kind;
    renderStatus();
    // 同步写系统剪贴板，资源管理器可以直接粘贴；失败不影响应用内剪贴板。
    apiClipboardWrite(paths, mode === "move").catch((err) => {
      flash(`写系统剪贴板失败：${err && err.message ? err.message : err}`);
    });
    if (mode === "move") flash(`已剪切 ${paths.length} 项`);
  }

  function copySelected(p) {
    if (archiveReadonly(p)) return;
    setClipboardFromSelection(p, "copy");
  }

  function cutSelected(p) {
    if (archiveReadonly(p)) return;
    setClipboardFromSelection(p, "move");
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
        if (mode === "move") {
          const movePaths = paths.slice();
          clipboard.path = null;
          clipboard.paths = [];
          renderStatus();
          watchMoveOutcome(result.taskIds, movePaths);
        }
      }
      reloadPane(p);
    } catch (err) {
      fail(p, err);
    }
  }

  /** 移动任务失败/取消后恢复系统剪贴板的“剪切”状态，避免源文件还在却丢了剪切标记。 */
  function watchMoveOutcome(taskIds, paths) {
    const started = Date.now();
    const timer = setInterval(async () => {
      if (Date.now() - started > 120_000) {
        clearInterval(timer);
        return;
      }
      let list = [];
      try {
        list = await apiTransferList();
      } catch {
        return;
      }
      const relevant = list.filter((job) => taskIds.includes(job.id));
      if (relevant.length < taskIds.length) return;
      const terminal = new Set(["done", "failed", "cancelled", "skipped"]);
      if (!relevant.every((job) => terminal.has(job.state))) return;
      clearInterval(timer);
      const failed = relevant.some(
        (job) => job.state === "failed" || job.state === "cancelled"
      );
      if (!failed) {
        flash(`移动完成：${taskIds.length} 项`);
        return;
      }
      clipboard.paths = paths.slice();
      clipboard.path = paths[0] || null;
      clipboard.mode = "move";
      clipboard.kind = "file";
      renderStatus();
      apiClipboardWrite(paths, true).catch(() => {});
      flash("移动失败：源文件仍在，剪切状态已恢复，可重试粘贴");
    }, 700);
  }

  async function pasteIntoFolder(dirPath) {
    let paths = [];
    let externalMoving = false;
    try {
      const content = await apiClipboardRead();
      paths = content.paths || [];
      externalMoving = Boolean(content.moving);
    } catch {
      /* 回退到应用内剪贴板 */
    }
    if (!paths.length && (clipboard.paths.length || clipboard.path)) {
      paths = clipboard.paths.length ? clipboard.paths.slice() : [clipboard.path];
    }
    if (!paths.length) {
      flash("剪贴板里没有文件");
      return;
    }
    const mode =
      externalMoving || clipboard.mode === "move" ? "move" : "copy";
    try {
      let result = await apiPaste(paths, dirPath, mode, "ask");
      if (result.askRequired) {
        const policy = await askConflict(result.conflicts);
        if (!policy) return;
        result = await apiPaste(paths, dirPath, mode, policy);
      }
      if (result.taskIds && result.taskIds.length) {
        showTransfers();
        flash(`已加入${mode === "move" ? "移动" : "复制"}队列：${paths.length} 项`);
        if (mode === "move") {
          clipboard.path = null;
          clipboard.paths = [];
          renderStatus();
        }
      }
      const target = panes.get(dirPath);
      if (target) reloadPane(target);
    } catch (err) {
      flash(`粘贴失败：${err && err.message ? err.message : err}`);
    }
  }

  async function pasteInto(p) {
    if (archiveReadonly(p)) return;
    // 优先读系统剪贴板（与资源管理器互通）；没有文件时退回应用内剪贴板。
    let paths = [];
    let externalMoving = false;
    try {
      const content = await apiClipboardRead();
      paths = content.paths || [];
      externalMoving = Boolean(content.moving);
    } catch (err) {
      flash(`读系统剪贴板失败：${err && err.message ? err.message : err}`);
    }
    if (!paths.length && (clipboard.paths.length || clipboard.path)) {
      paths = clipboard.paths.length ? clipboard.paths.slice() : [clipboard.path];
    }
    if (!paths.length) {
      flash("剪贴板里没有文件");
      return;
    }
    const internalPaths = clipboard.paths.length ? clipboard.paths : [clipboard.path].filter(Boolean);
    const internalMatch =
      internalPaths.length > 0 &&
      paths.some((path) =>
        internalPaths.some((p) => p.toLowerCase() === path.toLowerCase())
      );
    const mode =
      (internalMatch && clipboard.mode === "move") || externalMoving ? "move" : "copy";
    await pastePaths(p, paths, mode);
  }

  async function deleteSelected(p, permanent = false) {
    if (archiveReadonly(p)) return;
    const entries = selectedEntries(p);
    if (!entries.length) return;
    if (permanent) {
      const label =
        entries.length === 1 ? `「${entries[0].name}」` : `这 ${entries.length} 项`;
      if (!window.confirm(`永久删除${label}？无法从回收站恢复。`)) return;
    }

    let removed = 0;
    let failed = 0;
    let quarantineNote = null;
    for (const e of entries) {
      const full = joinPath(p.path, e.name);
      try {
        const out = await apiDelete(full, permanent);
        removed += 1;
        if (!permanent) {
          pushUndo({
            label: `删除 ${e.name}`,
            run: () => apiRestore(out.kind, out.id, full),
          });
          if (out.kind === "quarantine") quarantineNote = out.note || "权限受限";
        }
      } catch {
        failed += 1;
      }
    }

    if (failed) {
      flash(`删除完成：成功 ${removed} 项，失败 ${failed} 项`);
    } else if (permanent) {
      flash(`已永久删除 ${removed} 项`);
    } else if (quarantineNote) {
      flash(`回收站不可用（${quarantineNote}），${removed} 项已移入私有回收区`);
    } else {
      flash(`已移入回收站 ${removed} 项（Ctrl+Z 或资源管理器可还原）`);
    }
    reloadPane(p);
  }

  async function renameSelected(p) {
    if (archiveReadonly(p)) return;
    const e = selectedEntry(p);
    if (!e) return;
    const name = window.prompt("重命名为", e.name);
    if (!name || name === e.name) return;
    try {
      const newPath = await apiRename(joinPath(p.path, e.name), name);
      moveTags(joinPath(p.path, e.name), newPath);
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

  // ---------------- 右键菜单 ----------------

  function closeContextMenu() {
    const menu = $("#ctxmenu");
    if (!menu) return;
    menu.classList.add("hidden");
    menu.innerHTML = "";
  }

  function showContextMenu(x, y, items) {
    const menu = $("#ctxmenu");
    if (!menu) return;
    menu.innerHTML = "";
    for (const item of items) {
      if (!item) continue;
      if (item.separator) {
        const sep = document.createElement("div");
        sep.className = "ctx-sep";
        menu.appendChild(sep);
        continue;
      }
      const btn = document.createElement("button");
      btn.className = "ctx-item" + (item.danger ? " danger" : "");
      btn.textContent = item.label;
      if (item.swatch) {
        const sw = document.createElement("i");
        sw.className = `tag-dot tag-${item.swatch}`;
        btn.prepend(sw);
      }
      if (item.hint) {
        const hint = document.createElement("span");
        hint.className = "ctx-hint";
        hint.textContent = item.hint;
        btn.appendChild(hint);
      }
      btn.disabled = Boolean(item.disabled);
      btn.addEventListener("click", () => {
        closeContextMenu();
        item.action();
      });
      menu.appendChild(btn);
    }
    menu.classList.remove("hidden");
    const rect = menu.getBoundingClientRect();
    menu.style.left = `${Math.max(4, Math.min(x, window.innerWidth - rect.width - 8))}px`;
    menu.style.top = `${Math.max(4, Math.min(y, window.innerHeight - rect.height - 8))}px`;
  }

  function showEntryMenu(p, x, y) {
    const entries = selectedEntries(p);
    if (!entries.length) return;
    const single = entries.length === 1 ? entries[0] : null;
    const dirPath =
      single && single.kind === "dir" ? joinPath(p.path, single.name) : null;
    const archiveFile = single && single.kind === "file" && ARCHIVE_RE.test(single.name) && !inArchive(p.path)
      ? joinPath(p.path, single.name)
      : null;
    if (inArchive(p.path)) {
      showContextMenu(x, y, [
        single && { label: single.kind === "dir" ? "打开" : "打开（解压到缓存）", action: () => openEntry(p, single) },
        { separator: true },
        { label: `解压${entries.length > 1 ? `选中 ${entries.length} 项` : ""}到压缩包所在文件夹`, action: () => extractItems(p) },
        { label: "复制路径", action: () => copyText(selectedPaths(p).join("\r\n")) },
      ]);
      return;
    }
    showContextMenu(x, y, [
      single && { label: "打开", hint: "Enter", action: () => openEntry(p, single) },
      archiveFile && { label: "浏览压缩包内容", action: () => navigate(archiveFile + "!") },
      archiveFile && {
        label: `解压到“${single.name.replace(/(\.tar)?\.[^.]+$/i, "")}”文件夹`,
        action: () => extractArchive(archiveFile, "folder"),
      },
      archiveFile && { label: "解压到此处", action: () => extractArchive(archiveFile, "here") },
      single &&
        single.kind === "dir" && {
          label: "在新标签页打开",
          action: () => newTab(joinPath(p.path, single.name)),
        },
      { separator: true },
      {
        label: entries.length > 1 ? `复制 (${entries.length} 项)` : "复制",
        hint: "Ctrl+C",
        action: () => copySelected(p),
      },
      {
        label: entries.length > 1 ? `剪切 (${entries.length} 项)` : "剪切",
        hint: "Ctrl+X",
        action: () => cutSelected(p),
      },
      { label: "粘贴到此处", hint: "Ctrl+V", action: () => pasteInto(p) },
      currentTab().right && { label: "复制到另一栏", hint: "Shift+F5", action: () => transferToOtherPane("copy") },
      currentTab().right && { label: "移动到另一栏", hint: "Shift+F6", action: () => transferToOtherPane("move") },
      dirPath && { label: "在另一栏打开", hint: "Ctrl+Shift+O", action: () => openInOtherPane() },
      dirPath && {
        label: "粘贴到此文件夹",
        action: () => pasteIntoFolder(dirPath),
      },
      { separator: true },
      single && { label: "重命名", hint: "F2", action: () => renameSelected(p) },
      entries.length > 1 && {
        label: `批量重命名 (${entries.length} 项)`,
        action: () => openBatchRename(p),
      },
      { label: "删除（回收站）", hint: "Delete", danger: true, action: () => deleteSelected(p, false) },
      { label: "永久删除", hint: "Shift+Del", danger: true, action: () => deleteSelected(p, true) },
      { separator: true },
      dirPath && {
        label: isFavorite(dirPath) ? "取消收藏" : "收藏此文件夹",
        action: () => toggleFavorite(dirPath, single.name, "dir", ""),
      },
      dirPath && {
        label: "收藏到分组…",
        action: () => favoriteGroupPrompt(dirPath, single.name, "dir"),
      },
      {
        label: "复制路径",
        action: () => copyText(selectedPaths(p).join("\r\n")),
      },
      single && {
        label: "在资源管理器中显示",
        action: () => {
          apiReveal(selectedPaths(p)[0]).catch((err) => {
            flash(`打开资源管理器失败：${err && err.message ? err.message : err}`);
          });
        },
      },
      {
        label: "颜色标签…",
        // 推迟到本次点击处理完再弹：否则同一次点击会被全局“点空白关菜单”立即关掉
        action: () => setTimeout(() => showTagMenu(selectedPaths(p), x, y), 0),
      },
      { separator: true },
      {
        label: "更多选项（系统菜单）",
        hint: "Shift+右键",
        action: () => openSystemMenu(p, false),
      },
      { label: "属性", hint: "Alt+Enter", action: () => showProperties(p) },
      { label: "刷新", hint: "F5", action: () => reloadPane(p) },
    ]);
  }

  // 系统菜单里的删除/重命名/剪切/复制/粘贴已被后端过滤（由本程序自己的命令负责冲突与撤销），
  // 其余命令（打开方式、发送到、压缩、Git、杀毒扫描……）交给系统执行，执行后监视器会触发刷新。
  async function openSystemMenu(p, extended) {
    const paths = selectedPaths(p);
    if (!paths.length) return;
    try {
      const verb = await apiShellMenu(paths, extended);
      if (verb !== null && verb !== undefined) setTimeout(() => reloadPane(p), 400);
    } catch (err) {
      flash(`系统菜单：${err && err.message ? err.message : err}`);
    }
  }

  function openTerminalHere(path) {
    if (!isDesktop) {
      flash("浏览器预览模式不能打开终端");
      return;
    }
    invoke("open_terminal", { path }).catch((err) => flash(`打开终端：${err && err.message ? err.message : err}`));
  }

  function showBlankMenu(p, x, y) {
    showContextMenu(x, y, [
      { label: "在此打开终端", hint: "Ctrl+`", action: () => openTerminalHere(p.path) },
      { label: "新建文件夹", action: () => newFolder(p) },
      { label: "粘贴", action: () => pasteInto(p) },
      { label: "全选", action: () => selectAll(p) },
      { separator: true },
      {
        label: isFavorite(p.path) ? "取消收藏当前目录" : "收藏当前目录",
        action: () => toggleFavorite(p.path, baseName(p.path), "dir", ""),
      },
      {
        label: "收藏到分组…",
        action: () => favoriteGroupPrompt(p.path, baseName(p.path), "dir"),
      },
      { label: "复制当前路径", action: () => copyText(p.path) },
      { label: "在此搜索", action: () => openSearch(p.path) },
      { label: "刷新", action: () => reloadPane(p) },
    ]);
  }

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
      flash("已复制路径");
    } catch {
      const ta = document.createElement("textarea");
      ta.value = text;
      document.body.appendChild(ta);
      ta.select();
      try {
        document.execCommand("copy");
        flash("已复制路径");
      } catch {
        flash("复制路径失败");
      }
      ta.remove();
    }
  }

  function baseName(path) {
    return String(path).replace(/[\\/]+$/, "").split(/[\\/]/).pop() || path;
  }

  function showShortcuts() {
    const rows = [
      ["Ctrl+T / Ctrl+W", "新建 / 关闭标签页"],
      ["Ctrl+\\ / Tab", "双栏 / 切换焦点"],
      ["Ctrl+M", "列表 / 多列视图"],
      ["Ctrl+K / Ctrl+Shift+P", "命令面板：命令、收藏、最近、路径"],
      ["Shift+F5 / Shift+F6", "复制 / 移动选中项到另一栏"],
      ["Shift+F2", "比较两栏，选中不同或更新的文件"],
      ["Ctrl+U", "交换两栏"],
      ["Ctrl+Shift+O", "在另一栏打开（选中的文件夹或当前文件夹）"],
      ["Ctrl+Shift+\\", "双栏上下 / 左右排列"],
      ["Ctrl+Shift+T", "重新打开刚关闭的标签页"],
      ["Ctrl+Shift+G", "当前栏在列表与缩略图网格之间切换"],
      ["直接打字", "快速过滤当前文件夹（Esc 清除）"],
      ["Ctrl+`", "在当前文件夹打开终端"],
      ["Ctrl+Alt+E", "全局唤出窗口（任意程序中）"],
      ["Ctrl+Shift+F", "全盘秒搜（MFT 索引）"],
      ["Shift+右键", "系统右键菜单（含第三方扩展）"],
      ["Ctrl+F", "搜索当前目录"],
      ["Ctrl+L", "编辑地址栏"],
      ["Ctrl+H", "显示 / 隐藏文件"],
      ["Ctrl+A", "全选已载入项"],
      ["Ctrl+C / X / V", "复制 / 剪切 / 粘贴"],
      ["Ctrl+Z", "撤销最近一次操作"],
      ["Ctrl+D", "收藏当前目录"],
      ["F2", "重命名（多选时批量重命名）"],
      ["Delete / Shift+Delete", "回收站 / 永久删除"],
      ["F5 / Ctrl+R", "刷新"],
      ["F7 / Ctrl+Shift+N", "新建文件夹"],
      ["Space", "快速预览"],
      ["Alt+← / Alt+→", "后退 / 前进"],
      ["Alt+Enter", "属性"],
      ["Ctrl+, / F1", "设置 / 本帮助"],
    ];
    const backdrop = document.createElement("div");
    backdrop.className = "conflict-backdrop";
    backdrop.innerHTML = `
      <div class="conflict-dialog props-dialog" role="dialog" aria-modal="true">
        <h3>快捷键</h3>
        <div class="props-list shortcuts">${rows
          .map(
            ([key, text]) =>
              `<div class="props-line"><span class="kbd">${escapeHtml(
                key
              )}</span><span>${escapeHtml(text)}</span></div>`
          )
          .join("")}</div>
        <div class="conflict-actions"><button id="shortcuts-close" class="primary">关闭</button></div>
      </div>`;
    document.body.appendChild(backdrop);
    const close = () => backdrop.remove();
    backdrop.addEventListener("click", (e) => {
      if (e.target === backdrop) close();
    });
    const button = backdrop.querySelector("#shortcuts-close");
    if (button) button.addEventListener("click", close);
    const onKey = (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        close();
        document.removeEventListener("keydown", onKey, true);
      }
    };
    document.addEventListener("keydown", onKey, true);
  }

  function showProperties(p) {
    const entries = selectedEntries(p);
    if (!entries.length) return;
    if (isDesktop) {
      apiShellProperties(selectedPaths(p)).catch((err) => {
        flash(`系统属性不可用，显示简要信息：${err && err.message ? err.message : err}`);
        showPropertiesSummary(p, entries);
      });
      return;
    }
    showPropertiesSummary(p, entries);
  }

  function showPropertiesSummary(p, entries) {
    const total = entries.reduce((sum, e) => sum + (e.size || 0), 0);
    const newest = entries.reduce(
      (max, e) => Math.max(max, e.mtimeMs || 0),
      0
    );
    const rows = entries
      .slice(0, 30)
      .map(
        (e) =>
          `<div class="props-line"><span>${escapeHtml(e.name)}</span><span class="muted">${
            e.kind === "dir" ? "文件夹" : fmtSize(e.size)
          }</span></div>`
      )
      .join("");
    const more =
      entries.length > 30
        ? `<div class="muted">…共 ${entries.length} 项</div>`
        : "";
    const backdrop = document.createElement("div");
    backdrop.className = "conflict-backdrop";
    backdrop.innerHTML = `
      <div class="conflict-dialog props-dialog" role="dialog" aria-modal="true">
        <h3>属性</h3>
        <div class="props-line"><span>项目</span><span>${entries.length} 项</span></div>
        <div class="props-line"><span>总大小</span><span>${fmtSize(total)}</span></div>
        <div class="props-line"><span>最近修改</span><span>${fmtTime(newest)}</span></div>
        <div class="props-line"><span>位置</span><span class="muted">${escapeHtml(p.path)}</span></div>
        <div class="props-list">${rows}${more}</div>
        <div class="conflict-actions"><button id="props-close" class="primary">关闭</button></div>
      </div>`;
    document.body.appendChild(backdrop);
    const close = () => backdrop.remove();
    backdrop.addEventListener("click", (e) => {
      if (e.target === backdrop) close();
    });
    const button = backdrop.querySelector("#props-close");
    if (button) button.addEventListener("click", close);
    const onKey = (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        close();
        document.removeEventListener("keydown", onKey, true);
      }
    };
    document.addEventListener("keydown", onKey, true);
  }

  // ---------------- 批量重命名 ----------------

  let renameTimer = null;

  async function openBatchRename(p) {
    if (archiveReadonly(p)) return;
    const entries = selectedEntries(p);
    if (entries.length < 2) {
      renameSelected(p);
      return;
    }
    const paths = entries.map((e) => joinPath(p.path, e.name));
    const layer = $("#rename");
    const card = $("#rename-card");
    if (!layer || !card) return;

    card.innerHTML = `
      <div class="settings-head">
        <h2>批量重命名 ${entries.length} 项</h2>
        <button class="preview-close" id="rn-close" title="关闭">×</button>
      </div>
      <div class="rename-form">
        <label>命名模板 <input id="rn-template" value="{name}_{n}" /></label>
        <div class="rename-row">
          <label>起始编号 <input id="rn-start" type="number" value="1" min="0" /></label>
          <label>编号位数 <input id="rn-width" type="number" value="2" min="1" max="12" /></label>
          <label class="inline"><input id="rn-keep" type="checkbox" checked /> 保留扩展名</label>
        </div>
        <div class="rename-row">
          <label>查找 <input id="rn-find" placeholder="可选" /></label>
          <label>替换为 <input id="rn-replace" placeholder="可选" /></label>
        </div>
        <label>大小写
          <select id="rn-case">
            <option value="keep">保持</option>
            <option value="lower">小写</option>
            <option value="upper">大写</option>
          </select>
        </label>
        <div class="rename-preview" id="rn-preview"></div>
        <div class="rename-error" id="rn-error"></div>
        <div class="settings-actions">
          <button id="rn-cancel">取消</button>
          <button id="rn-apply" class="primary">应用</button>
        </div>
        <p class="muted">占位符：{name} 原名、{ext} 扩展名、{n} 编号。改名失败不会留下半成品。</p>
      </div>`;
    layer.classList.remove("hidden");

    const readRule = () => ({
      template: $("#rn-template").value,
      start: Number($("#rn-start").value) || 0,
      step: 1,
      width: Number($("#rn-width").value) || 1,
      find: $("#rn-find").value,
      replace: $("#rn-replace").value,
      case: $("#rn-case").value,
      keepExt: $("#rn-keep").checked,
    });

    const refresh = async () => {
      const previewEl = $("#rn-preview");
      const errEl = $("#rn-error");
      if (!previewEl || !errEl) return;
      try {
        const plan = await apiBatchPreview(paths, readRule());
        errEl.textContent = "";
        if (!plan.length) {
          previewEl.innerHTML = '<div class="muted">名称没有变化</div>';
          return;
        }
        previewEl.innerHTML = plan
          .slice(0, 200)
          .map(
            (item) =>
              `<div class="rename-line"><span>${escapeHtml(item.oldName)}</span><span class="muted">→</span><span>${escapeHtml(item.newName)}</span></div>`
          )
          .join("");
        if (plan.length > 200) {
          previewEl.insertAdjacentHTML(
            "beforeend",
            `<div class="muted">…共 ${plan.length} 项</div>`
          );
        }
      } catch (err) {
        previewEl.innerHTML = "";
        errEl.textContent = String(err && err.message ? err.message : err);
      }
    };

    const onInput = () => {
      if (renameTimer) clearTimeout(renameTimer);
      renameTimer = setTimeout(refresh, 180);
    };
    for (const id of [
      "rn-template",
      "rn-start",
      "rn-width",
      "rn-find",
      "rn-replace",
      "rn-keep",
      "rn-case",
    ]) {
      const el = $("#" + id);
      if (el) {
        el.addEventListener("input", onInput);
        el.addEventListener("change", onInput);
      }
    }

    $("#rn-close").addEventListener("click", closeRename);
    $("#rn-cancel").addEventListener("click", closeRename);
    $("#rn-apply").addEventListener("click", async () => {
      try {
        const applied = await apiBatchApply(paths, readRule());
        if (applied.length) {
          pushUndo({
            label: `批量重命名 ${applied.length} 项`,
            run: () => apiBatchReverse(applied),
          });
        }
        closeRename();
        flash(`已重命名 ${applied.length} 项（Ctrl+Z 撤销）`);
        reloadPane(p);
      } catch (err) {
        const errEl = $("#rn-error");
        if (errEl) errEl.textContent = String(err && err.message ? err.message : err);
      }
    });
    await refresh();
  }

  function closeRename() {
    if (renameTimer) {
      clearTimeout(renameTimer);
      renameTimer = null;
    }
    const layer = $("#rename");
    if (layer) layer.classList.add("hidden");
  }

  // ---------------- 文件名搜索 ----------------

  const searchState = { id: null, since: 0, timer: null, root: null, query: "", mode: "dir", seq: 0, cursor: -1 };

  function setSearchMode(mode) {
    searchState.mode = mode;
    for (const b of document.querySelectorAll("[data-search-mode]")) {
      b.classList.toggle("active", b.dataset.searchMode === mode);
    }
    const input = $("#search-input");
    if (input) {
      input.placeholder =
        mode === "all"
          ? "全盘搜索：多个关键词用空格分隔，支持 * ?"
          : mode === "content"
            ? "在文件内容里查找文本（忽略大小写，至少 2 个字符，按 Enter 开始）"
            : "搜索当前目录（支持 * ?）";
    }
    if (mode === "all") refreshMftStatus();
    else if (mode === "content") setSearchStatus(`在 ${searchState.root} 的文件内容中查找（跳过二进制、16MB 以上文件和 .git / node_modules）`);
    else setSearchStatus(`在 ${searchState.root} 中搜索`);
    if (input && input.value.trim()) runSearch();
  }

  function fmtAge(ms) {
    const m = Math.max(0, Math.round((Date.now() - ms) / 60000));
    if (m < 1) return "刚刚";
    if (m < 60) return `${m} 分钟前`;
    const h = Math.round(m / 60);
    if (h < 48) return `${h} 小时前`;
    return `${Math.round(h / 24)} 天前`;
  }

  async function refreshMftStatus() {
    try {
      const st = await apiMftStatus();
      searchState.mft = st;
      const box = $("#search-results");
      if (!st.drives.length) {
        setSearchStatus("尚未建立全盘索引");
        if (box && !$("#search-input").value.trim()) {
          box.innerHTML = "";
          const tip = document.createElement("div");
          tip.className = "search-empty";
          tip.innerHTML =
            "<p>全盘秒搜读取 NTFS 主文件表（MFT），百万文件一秒内出结果。</p>" +
            "<p>建立索引需要<b>一次</b>管理员授权（UAC）；之后本程序仍以普通权限运行。</p>";
          const btn = document.createElement("button");
          btn.className = "btn-primary";
          btn.textContent = `建立全盘索引（${st.available.join(" ") || "本地盘"}）`;
          btn.addEventListener("click", buildMft);
          tip.appendChild(btn);
          box.appendChild(tip);
        }
        return;
      }
      const n = st.drives.reduce((a, d) => a + d.count, 0);
      const synced = Math.min(...st.drives.map((d) => d.syncedAtMs || d.builtAtMs));
      const live = st.live ? `实时跟踪中（已更新 ${st.liveApplied}）` : "未实时跟踪";
      setSearchStatus(
        `${st.drives.map((d) => d.root.replace("\\", "")).join(" ")} · ${n.toLocaleString()} 项 · ${live} · 上次同步 ${fmtAge(synced)}`
      );
      const el = $("#search-status");
      if (el && !st.building) {
        const mk = (label, title, mode) => {
          const b = document.createElement("button");
          b.className = "status-link";
          b.textContent = label;
          b.title = title;
          b.addEventListener("click", () => buildMft(mode));
          return b;
        };
        el.append(
          mk("同步", "补读程序关闭期间的改动（USN 日志，需一次管理员授权，通常数秒）", "sync"),
          mk("重建", "完整重新枚举 MFT（需一次管理员授权）", "full")
        );
      }
    } catch (err) {
      setSearchStatus(`全盘索引不可用：${err && err.message ? err.message : err}`);
    }
  }

  async function buildMft(mode = "sync") {
    setSearchStatus(
      mode === "full"
        ? "正在重建全盘索引（请在 UAC 弹窗中允许）…"
        : "正在同步离线改动（请在 UAC 弹窗中允许）…"
    );
    try {
      await apiMftBuild(mode);
      flash(mode === "full" ? "全盘索引已重建" : "全盘索引已同步");
    } catch (err) {
      flash(`建立全盘索引：${err && err.message ? err.message : err}`);
    }
    const box = $("#search-results");
    if (box) box.innerHTML = "";
    await refreshMftStatus();
    if ($("#search-input").value.trim()) runSearch();
  }

  function openSearch(root, mode) {
    const panel = $("#search-panel");
    if (!panel) return;
    stopSearch(true);
    searchState.root = root || activePath();
    searchState.cursor = -1;
    searchState.query = "";
    searchState.since = 0;
    panel.classList.remove("hidden");
    const input = $("#search-input");
    const results = $("#search-results");
    if (results) results.innerHTML = "";
    if (input) {
      input.value = "";
      input.focus();
    }
    setSearchMode(mode || searchState.mode || "dir");
  }

  function setSearchStatus(text) {
    const el = $("#search-status");
    if (el) el.textContent = text;
  }

  function closeSearch() {
    stopSearch(true);
    const panel = $("#search-panel");
    if (panel) panel.classList.add("hidden");
  }

  function stopSearch(silent) {
    if (searchState.timer) {
      clearTimeout(searchState.timer);
      searchState.timer = null;
    }
    if (searchState.id != null) {
      apiSearchClose(searchState.id).catch(() => {});
      searchState.id = null;
    }
    if (searchState.contentId != null) {
      if (isDesktop) invoke("content_search_cancel", { id: searchState.contentId }).catch(() => {});
      searchState.contentId = null;
    }
    if (!silent) setSearchStatus("已停止搜索");
  }

  async function runSearch() {
    const input = $("#search-input");
    if (!input) return;
    const query = input.value.trim();
    if (!query) {
      stopSearch(true);
      setSearchStatus("输入文件名开始搜索");
      return;
    }
    stopSearch(true);
    searchState.query = query;
    searchState.since = 0;
    searchState.cursor = -1;
    const results = $("#search-results");
    if (searchState.mode === "content") {
      if (!isDesktop) {
        setSearchStatus("浏览器预览模式没有内容搜索");
        return;
      }
      if (results) results.innerHTML = "";
      setSearchStatus("内容搜索中…");
      try {
        const id = await invoke("content_search_start", { root: searchState.root, query, includeHidden: state.showHidden });
        searchState.contentId = id;
        searchState.since = 0;
        const tick = async () => {
          if (searchState.contentId !== id) return;
          const snap = await invoke("content_search_poll", { id, since: searchState.since });
          if (searchState.contentId !== id) return;
          searchState.since = snap.next;
          appendSearchHits(snap.hits);
          if (snap.error) return setSearchStatus(`搜索失败：${snap.error}`);
          setSearchStatus(snap.done ? `内容匹配 ${snap.next} 个文件 · 扫描 ${snap.scanned.toLocaleString()} 项` : `内容搜索中… 已找到 ${snap.next} 个`);
          if (!snap.done) searchState.timer = setTimeout(tick, 300);
        };
        tick();
      } catch (err) {
        setSearchStatus(`搜索失败：${err && err.message ? err.message : err}`);
      }
      return;
    }
    if (searchState.mode === "all") {
      const seq = ++searchState.seq;
      try {
        const r = await apiMftSearch(query, state.showHidden, null);
        if (seq !== searchState.seq) return;
        if (results) results.innerHTML = "";
        if (!r.indexed) {
          refreshMftStatus();
          return;
        }
        appendSearchHits(r.hits.map((h) => ({ name: h.name, path: h.path, is_dir: h.isDir })));
        setSearchStatus(
          `${r.total.toLocaleString()} 个结果${r.total > r.hits.length ? `（显示前 ${r.hits.length}）` : ""} · ${r.elapsedMs} ms · 索引 ${r.indexed.toLocaleString()} 项`
        );
      } catch (err) {
        setSearchStatus(`搜索失败：${err && err.message ? err.message : err}`);
      }
      return;
    }
    if (results) results.innerHTML = "";
    setSearchStatus("搜索中…");
    try {
      searchState.id = await apiSearchStart(
        searchState.root,
        query,
        state.showHidden
      );
      pollSearch(searchState.id);
    } catch (err) {
      setSearchStatus(`搜索失败：${err && err.message ? err.message : err}`);
    }
  }

  async function pollSearch(id) {
    if (searchState.id !== id) return;
    try {
      const snap = await apiSearchPoll(id, searchState.since);
      if (searchState.id !== id) return;
      searchState.since = snap.next;
      appendSearchHits(snap.hits);
      const base = snap.error
        ? `失败：${snap.error}`
        : snap.building
          ? `后台索引中… 已索引 ${snap.indexed} 项`
          : `${snap.matched} 个结果 · 索引 ${snap.indexed} 项${
              snap.truncated ? " · 已截断" : ""
            }`;
      setSearchStatus(snap.done ? base : `搜索中… ${base}`);
      if (!snap.done) {
        searchState.timer = setTimeout(() => pollSearch(id), 300);
      }
    } catch (err) {
      setSearchStatus(`搜索失败：${err && err.message ? err.message : err}`);
    }
  }

  function appendSearchHits(hits) {
    const box = $("#search-results");
    if (!box) return;
    for (const hit of hits) {
      const row = document.createElement("div");
      row.className = "search-row" + (hit.is_dir ? " dir" : "");
      const ico = document.createElement("span");
      ico.className = "search-glyph";
      ico.textContent = hit.is_dir ? "▸" : "·";
      const name = document.createElement("span");
      name.className = "search-name";
      name.textContent = hit.name;
      const path = document.createElement("span");
      path.className = "search-path";
      path.textContent = hit.path;
      row.append(ico, name, path);
      row.title = hit.path;
      row._hit = hit;
      row.addEventListener("click", () => openSearchHit(hit));
      box.appendChild(row);
    }
  }

  function openSearchHit(hit) {
    if (hit.is_dir) {
      navigate(hit.path);
    } else {
      state.pendingSelect = { parent: parentOf(hit.path), name: hit.name };
      navigate(parentOf(hit.path));
    }
    closeSearch();
  }

  function moveSearchCursor(delta) {
    const rows = [...document.querySelectorAll("#search-results .search-row")];
    if (!rows.length) return;
    searchState.cursor = Math.max(0, Math.min(rows.length - 1, searchState.cursor + delta));
    rows.forEach((r, i) => r.classList.toggle("cursor", i === searchState.cursor));
    rows[searchState.cursor].scrollIntoView({ block: "nearest" });
  }

  // ---------------- 命令面板（Ctrl+K / Ctrl+Shift+P） ----------------
  // 一个输入框跑遍：命令、收藏、最近、位置、直接输入路径。纯前端，无后端开销。

  function toggleHidden() {
    state.showHidden = !state.showHidden;
    try {
      localStorage.setItem("ae.hidden", state.showHidden ? "1" : "0");
    } catch {
      /* 隐私模式忽略 */
    }
    for (const pane of panes.values()) {
      pane.entries = [];
      pane.total = null;
      pane.cursor = null;
      pane.done = false;
      pane.pumping = false;
      pane.selected = -1;
      pane.selection = new Set();
      pane.anchor = -1;
      pane.error = null;
    }
    renderAll();
    flash(state.showHidden ? "显示隐藏文件" : "不显示隐藏文件");
  }

  function paletteCommands() {
    const p = getPane(activePath());
    const cmd = (label, hint, run) => ({ kind: "cmd", label, hint, run });
    const list = [
      cmd("全盘搜索", "Ctrl+Shift+F", () => openSearch(activePath(), "all")),
      cmd("在此目录搜索", "Ctrl+F", () => openSearch(activePath(), "dir")),
      cmd("新建文件夹", "Ctrl+Shift+N", () => newFolder(p)),
      cmd("新标签页", "Ctrl+T", () => newTab(activePath())),
      cmd("关闭标签页", "Ctrl+W", () => closeTab(state.tabIndex)),
      cmd("切换双栏", "Ctrl+\\", () => toggleSplit()),
      cmd("复制选中项到另一栏", "Shift+F5", () => transferToOtherPane("copy")),
      cmd("移动选中项到另一栏", "Shift+F6", () => transferToOtherPane("move")),
      cmd("比较两栏（选中不同的文件）", "Shift+F2", () => compareTwoPanes()),
      cmd("交换两栏", "Ctrl+U", () => swapPanes()),
      cmd("在另一栏打开", "Ctrl+Shift+O", () => openInOtherPane()),
      cmd("同步导航两栏（开 / 关）", "", () => toggleSync()),
      cmd("双栏改为上下 / 左右排列", "Ctrl+Shift+\\", () => setSplitDir(state.splitDir === "v" ? "h" : "v")),
      cmd("重新打开刚关闭的标签页", "Ctrl+Shift+T", () => reopenClosedTab()),
      cmd("列表 / 缩略图网格（当前栏）", "Ctrl+Shift+G", () => toggleGridView()),
      cmd("切换视图（列表 / 多列）", "Ctrl+M", () => toggleView()),
      cmd("显示 / 隐藏隐藏文件", "Ctrl+H", () => toggleHidden()),
      cmd("刷新", "F5", () => reloadPane(p)),
      cmd("编辑地址栏", "Ctrl+L", () => p.openPathEditor && p.openPathEditor()),
      cmd("收藏当前文件夹", "Ctrl+D", () => toggleFavorite(activePath(), baseName(activePath()), "dir")),
      cmd("复制当前路径", "", () => copyText(activePath())),
      cmd("在资源管理器中打开当前文件夹", "", () => apiReveal(activePath()).catch(() => {})),
      cmd("在此打开终端", "Ctrl+`", () => openTerminalHere(activePath())),
      cmd("快速过滤当前文件夹", "直接打字", () => flash("在列表中直接输入文字即可过滤，Esc 清除")),
      cmd("撤销", "Ctrl+Z", () => undoLast()),
      cmd("快速预览", "Space", () => togglePreview()),
      cmd("系统右键菜单（选中项）", "Shift+右键", () => openSystemMenu(p, true)),
      cmd("属性（选中项）", "Alt+Enter", () => showProperties(p)),
      cmd("同步全盘索引（补读离线改动）", "UAC", () => {
        openSearch(activePath(), "all");
        buildMft("sync");
      }),
      cmd("完全重建全盘索引", "UAC", () => {
        openSearch(activePath(), "all");
        buildMft("full");
      }),
      cmd("设置", "Ctrl+,", () => openSettings()),
      cmd("快捷键帮助", "F1", () => showShortcuts()),
    ];
    THEMES.forEach((t, i) => list.push(cmd(`主题：${t.name || t.id}`, `Ctrl+Shift+${i + 1}`, () => applyTheme(t.id))));
    return list;
  }

  function paletteItems() {
    const seen = new Set();
    const items = [];
    const add = (kind, label, path) => {
      const key = (path || "").toLowerCase();
      if (!path || seen.has(key)) return;
      seen.add(key);
      items.push({ kind, label, hint: path, run: () => navigate(path) });
    };
    for (const f of state.prefs.favorites || []) add("fav", f.name || baseName(f.path), f.path);
    for (const h of state.prefs.history || []) add("recent", baseName(h.path || h) || h.path || h, h.path || h);
    for (const pl of state.places || []) add("place", pl.name || pl.path, pl.path);
    return paletteCommands().concat(items);
  }

  // 子序列模糊匹配：连续命中、词首命中加分；不匹配返回 -1。
  function fuzzyScore(text, query) {
    const t = text.toLowerCase();
    const q = query.toLowerCase();
    if (!q) return 0;
    const direct = t.indexOf(q);
    if (direct >= 0) return 1000 - direct * 2 - t.length * 0.1;
    let ti = 0;
    let score = 0;
    let run = 0;
    for (const ch of q) {
      const at = t.indexOf(ch, ti);
      if (at < 0) return -1;
      run = at === ti ? run + 1 : 0;
      score += 10 + run * 5 - (at - ti);
      if (at === 0 || " \\/._-（".includes(t[at - 1])) score += 8;
      ti = at + 1;
    }
    return score;
  }

  const paletteState = { items: [], shown: [], cursor: 0 };
  const KIND_TAG = { cmd: "命令", fav: "收藏", recent: "最近", place: "位置", path: "路径" };

  function openPalette() {
    const layer = $("#palette");
    if (!layer) return;
    closeContextMenu();
    paletteState.items = paletteItems();
    layer.classList.remove("hidden");
    const input = $("#palette-input");
    input.value = "";
    renderPalette("");
    input.focus();
  }

  function closePalette() {
    const layer = $("#palette");
    if (layer) layer.classList.add("hidden");
  }

  function renderPalette(query) {
    const q = query.trim();
    let shown;
    if (/^([a-zA-Z]:[\\/]|\\\\)/.test(q)) {
      shown = [{ kind: "path", label: `前往 ${q}`, hint: "Enter", run: () => navigate(q) }];
    } else {
      shown = paletteState.items
        .map((it) => ({ it, s: Math.max(fuzzyScore(it.label, q), fuzzyScore(it.hint || "", q) - 40) }))
        .filter((x) => x.s >= 0)
        .sort((a, b) => b.s - a.s)
        .slice(0, 60)
        .map((x) => x.it);
    }
    paletteState.shown = shown;
    paletteState.cursor = 0;
    const box = $("#palette-list");
    box.innerHTML = "";
    if (!shown.length) {
      const empty = document.createElement("div");
      empty.className = "palette-empty";
      empty.textContent = "没有匹配项 · 输入完整路径（如 D:\\work）可直接前往";
      box.appendChild(empty);
      return;
    }
    shown.forEach((it, i) => {
      const row = document.createElement("div");
      row.className = "palette-row" + (i === 0 ? " cursor" : "");
      const tag = document.createElement("span");
      tag.className = `palette-tag k-${it.kind}`;
      tag.textContent = KIND_TAG[it.kind] || "";
      const label = document.createElement("span");
      label.className = "palette-label";
      label.textContent = it.label;
      const hint = document.createElement("span");
      hint.className = "palette-hint";
      hint.textContent = it.hint || "";
      row.append(tag, label, hint);
      row.addEventListener("mousemove", () => movePalette(i - paletteState.cursor));
      row.addEventListener("click", () => runPalette(i));
      box.appendChild(row);
    });
  }

  function movePalette(delta) {
    const rows = document.querySelectorAll("#palette-list .palette-row");
    if (!rows.length) return;
    paletteState.cursor = Math.max(0, Math.min(rows.length - 1, paletteState.cursor + delta));
    rows.forEach((r, i) => r.classList.toggle("cursor", i === paletteState.cursor));
    rows[paletteState.cursor].scrollIntoView({ block: "nearest" });
  }

  function runPalette(i) {
    const it = paletteState.shown[i];
    closePalette();
    if (it) setTimeout(() => it.run(), 0);
  }

  // ---------------- 快速过滤（直接打字） ----------------
  // 在列表里直接输入字符即按名称过滤当前文件夹（后端在排序结果上过滤后分页，大目录也不卡）。
  // Backspace 删字，Esc 清除，离开文件夹自动清除。支持 * ? 通配。

  let qfilterTimer = null;

  function resetPaneData(pane) {
    pane.entries = [];
    pane.total = null;
    pane.cursor = null;
    pane.done = false;
    pane.pumping = false;
    pane.selected = -1;
    pane.selection = new Set();
    pane.anchor = -1;
    pane.error = null;
    pane.loadSeq = (pane.loadSeq || 0) + 1;
  }

  function setQuickFilter(p, text) {
    p.filter = text;
    updateQuickFilterBar(p);
    if (qfilterTimer) clearTimeout(qfilterTimer);
    qfilterTimer = setTimeout(() => {
      resetPaneData(p);
      renderAll();
    }, 120);
  }

  function updateQuickFilterBar(p) {
    const rootEl = p.root;
    if (!rootEl) return;
    let bar = rootEl.querySelector(".qfilter");
    if (!p.filter) {
      if (bar) bar.remove();
      return;
    }
    if (!bar) {
      bar = document.createElement("div");
      bar.className = "qfilter";
      const head = rootEl.querySelector(".colhead");
      head.after(bar);
    }
    const count = p.done && p.total != null ? `${p.entries.length} 项` : "过滤中…";
    bar.innerHTML = "";
    const k = document.createElement("span");
    k.className = "qfilter-k";
    k.textContent = "过滤";
    const v = document.createElement("span");
    v.className = "qfilter-v";
    v.textContent = p.filter;
    const n = document.createElement("span");
    n.className = "qfilter-n";
    n.textContent = `${count} · Backspace 删字 · Esc 清除`;
    const x = document.createElement("button");
    x.className = "preview-close";
    x.textContent = "×";
    x.title = "清除过滤 (Esc)";
    x.addEventListener("click", () => setQuickFilter(p, ""));
    bar.append(k, v, n, x);
  }

  // ---------------- 右侧停靠面板（预览 / 搜索） ----------------
  // 面板打开时工作区让出宽度（--dock-r），左边缘可拖动调宽并记住。参考 OneCommander 的
  // 停靠预览交互，但只是 CSS 布局，没有额外的线程或轮询。

  const DOCKS = [
    { id: "preview", key: "ae.dock.preview", cssVar: "--preview-w", def: 520 },
    { id: "search-panel", key: "ae.dock.search", cssVar: "--search-w", def: 460 },
  ];

  function dockWidth(d) {
    let w = d.def;
    try {
      w = Number(localStorage.getItem(d.key)) || d.def;
    } catch {
      /* ignore */
    }
    return Math.max(280, Math.min(w, Math.round(window.innerWidth * 0.6)));
  }

  function updateDock() {
    let right = 0;
    for (const d of DOCKS) {
      const el = document.getElementById(d.id);
      document.documentElement.style.setProperty(d.cssVar, `${dockWidth(d)}px`);
      if (el && !el.classList.contains("hidden")) right = Math.max(right, el.getBoundingClientRect().width);
    }
    document.documentElement.style.setProperty("--dock-r", `${Math.round(right)}px`);
  }

  function initDocks() {
    for (const d of DOCKS) {
      const el = document.getElementById(d.id);
      if (!el) continue;
      const grip = document.createElement("div");
      grip.className = "dock-grip";
      grip.title = "拖动调整宽度 · 双击恢复默认";
      grip.addEventListener("pointerdown", (e) => {
        e.preventDefault();
        grip.setPointerCapture(e.pointerId);
        grip.classList.add("active");
        document.body.classList.add("col-resizing");
        const move = (ev) => {
          const w = Math.max(280, Math.min(window.innerWidth - ev.clientX, Math.round(window.innerWidth * 0.6)));
          try {
            localStorage.setItem(d.key, String(w));
          } catch {
            /* ignore */
          }
          updateDock();
        };
        const up = () => {
          grip.classList.remove("active");
          document.body.classList.remove("col-resizing");
          grip.removeEventListener("pointermove", move);
          grip.removeEventListener("pointerup", up);
        };
        grip.addEventListener("pointermove", move);
        grip.addEventListener("pointerup", up);
      });
      grip.addEventListener("dblclick", () => {
        try {
          localStorage.removeItem(d.key);
        } catch {
          /* ignore */
        }
        updateDock();
      });
      el.appendChild(grip);
      new MutationObserver(updateDock).observe(el, { attributes: true, attributeFilter: ["class"] });
    }
    window.addEventListener("resize", updateDock);
    let gridResize = null;
    window.addEventListener("resize", () => {
      clearTimeout(gridResize);
      gridResize = setTimeout(() => {
        for (const pane of panes.values()) if (pane.viewEls) renderRows(pane);
      }, 120);
    });
    updateDock();
  }

  // ---------------- 外部打开请求（命令行 / 打开方式 / 其他实例转发） ----------------

  let openPumpStarted = false;
  let firstOpen = true;

  async function pumpOpenRequests() {
    let list = [];
    try {
      list = await invoke("take_open_requests");
    } catch {
      return;
    }
    for (const req of list) {
      const dir = req.isDir ? req.path : parentOf(req.path);
      if (!req.isDir) state.pendingSelect = { parent: dir, name: baseName(req.path) };
      // 启动时带的第一个路径直接用当前标签，之后的都开新标签。
      if (firstOpen) navigate(dir);
      else newTab(dir);
      firstOpen = false;
    }
    firstOpen = false;
  }

  function startOpenPump() {
    if (!isDesktop || openPumpStarted) return;
    openPumpStarted = true;
    pumpOpenRequests();
    setInterval(pumpOpenRequests, 500);
  }

  // ---------------- 键盘 ----------------

  function moveSelection(delta, extend = false) {
    const p = getPane(activePath());
    if (!p.entries.length) return;
    const next = Math.max(0, Math.min(p.entries.length - 1, p.selected + delta));
    if (extend) {
      extendSelection(p, next);
      notify(p);
      ensureVisible(p);
    } else {
      selectIndex(p, next);
    }
  }

  function onKey(e) {
    const tag = document.activeElement ? document.activeElement.tagName : "";
    if (tag === "INPUT" || tag === "TEXTAREA") return;

    const p = getPane(activePath());
    if (e.key === "F1" || (e.ctrlKey && e.key === "/")) {
      e.preventDefault();
      showShortcuts();
      return;
    }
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
    // 快速过滤：可打印字符（空格留给预览）直接进入过滤
    if (!e.ctrlKey && !e.altKey && !e.metaKey && e.key.length === 1 && e.key !== " " && state.view !== "miller") {
      e.preventDefault();
      setQuickFilter(p, (p.filter || "") + e.key);
      return;
    }
    if (p.filter && e.key === "Backspace") {
      e.preventDefault();
      setQuickFilter(p, p.filter.slice(0, -1));
      return;
    }
    if (p.filter && e.key === "Escape") {
      e.preventDefault();
      setQuickFilter(p, "");
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "l") {
      e.preventDefault();
      if (p.openPathEditor) p.openPathEditor();
      return;
    }
    if (e.ctrlKey && (e.key === "`" || e.code === "Backquote")) {
      e.preventDefault();
      openTerminalHere(activePath());
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "z") {
      e.preventDefault();
      undoLast();
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "f") {
      e.preventDefault();
      openSearch(activePath(), e.shiftKey ? "all" : "dir");
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "d") {
      e.preventDefault();
      toggleFavorite(activePath(), baseName(activePath()), "dir");
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "a") {
      e.preventDefault();
      selectAll(p);
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "h") {
      e.preventDefault();
      toggleHidden();
      return;
    }
    if (e.ctrlKey && (e.key.toLowerCase() === "k" || (e.shiftKey && e.key.toLowerCase() === "p"))) {
      e.preventDefault();
      openPalette();
      return;
    }
    if (e.ctrlKey && e.shiftKey && /^[1-4]$/.test(e.key)) {
      e.preventDefault();
      const pick = THEMES[Number(e.key) - 1];
      if (pick) applyTheme(pick.id);
      return;
    }
    if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "g") {
      e.preventDefault();
      toggleGridView();
      return;
    }
    if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "t") {
      e.preventDefault();
      reopenClosedTab();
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
    if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "n") {
      e.preventDefault();
      newFolder(p);
      return;
    }
    if (e.altKey && e.key === "Enter") {
      e.preventDefault();
      showProperties(p);
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "r") {
      e.preventDefault();
      reloadPane(p);
      return;
    }
    if (e.altKey && e.key === "ArrowLeft") {
      e.preventDefault();
      goBack();
      return;
    }
    if (e.altKey && e.key === "ArrowRight") {
      e.preventDefault();
      goForward();
      return;
    }
    if (viewModeOf(activeSide()) === "grid" && state.view !== "miller" && !e.altKey && !e.ctrlKey) {
      const cols = p.gridCols || 1;
      const step = { ArrowDown: cols, ArrowUp: -cols, ArrowRight: 1, ArrowLeft: -1 }[e.key];
      if (step) {
        e.preventDefault();
        moveSelection(step, e.shiftKey);
        return;
      }
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      moveSelection(1, e.shiftKey);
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
      const menu = $("#ctxmenu");
      if (menu && !menu.classList.contains("hidden")) {
        closeContextMenu();
        return;
      }
      const searchPanel = $("#search-panel");
      if (searchPanel && !searchPanel.classList.contains("hidden")) {
        closeSearch();
        return;
      }
      const renameLayer = $("#rename");
      if (renameLayer && !renameLayer.classList.contains("hidden")) {
        closeRename();
        return;
      }
      closePreview();
      return;
    }
    if (e.shiftKey && e.key === "F2") {
      e.preventDefault();
      compareTwoPanes();
      return;
    }
    if (e.shiftKey && (e.key === "F5" || e.key === "F6")) {
      e.preventDefault();
      transferToOtherPane(e.key === "F6" ? "move" : "copy");
      return;
    }
    if (e.ctrlKey && !e.shiftKey && e.key.toLowerCase() === "u") {
      e.preventDefault();
      swapPanes();
      return;
    }
    if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "o") {
      e.preventDefault();
      openInOtherPane();
      return;
    }
    if (e.ctrlKey && e.shiftKey && e.code === "Backslash") {
      e.preventDefault();
      setSplitDir(state.splitDir === "v" ? "h" : "v");
      return;
    }
    if (e.key === "F2") {
      e.preventDefault();
      if (selectedEntries(p).length > 1) openBatchRename(p);
      else renameSelected(p);
      return;
    }
    if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "c") {
      e.preventDefault();
      transferToOtherPane("copy");
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "c") {
      e.preventDefault();
      copySelected(p);
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "x") {
      e.preventDefault();
      cutSelected(p);
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "v") {
      e.preventDefault();
      pasteInto(p);
      return;
    }
    if (e.key === "ArrowUp") {
      e.preventDefault();
      moveSelection(-1, e.shiftKey);
      return;
    }
    if (e.key === "PageDown") {
      e.preventDefault();
      moveSelection(15, e.shiftKey);
      return;
    }
    if (e.key === "PageUp") {
      e.preventDefault();
      moveSelection(-15, e.shiftKey);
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

  // ---------------- 拖入冲突询问 ----------------

  let dropDialogOpen = false;

  async function pollPendingDrops() {
    if (!isDesktop || dropDialogOpen) return;
    let pending = [];
    try {
      pending = await apiDropPending();
    } catch {
      return;
    }
    if (!pending.length) return;
    const drop = pending[0];
    dropDialogOpen = true;
    try {
      const policy = await askConflict(drop.conflicts || []);
      if (policy) {
        const ids = await apiDropResolve(drop.id, policy);
        if (ids.length) {
          showTransfers();
          flash(
            `已加入${drop.moving ? "移动" : "复制"}队列：${ids.length} 项`
          );
        }
      } else {
        await apiDropDiscard(drop.id);
      }
    } catch (err) {
      flash(`处理拖入失败：${err && err.message ? err.message : err}`);
      await apiDropDiscard(drop.id).catch(() => {});
    } finally {
      dropDialogOpen = false;
    }
  }

  // ---------------- 启动 ----------------

  async function boot() {
    document.addEventListener("keydown", onKey);
    const closeBtn = $("#preview-close");
    if (closeBtn) closeBtn.addEventListener("click", closePreview);
    fillIcons(document.querySelector(".sidebar-foot"));
    const settingsBtn = $("#settings-open");
    if (settingsBtn) settingsBtn.addEventListener("click", openSettings);
    const helpBtn = $("#help-open");
    if (helpBtn) helpBtn.addEventListener("click", showShortcuts);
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
    try {
      state.prefs = await apiPrefs();
    } catch {
      /* 配置读不到不影响浏览 */
    }
    await loadTags();

    const historyClear = $("#history-clear");
    if (historyClear) {
      historyClear.addEventListener("click", async () => {
        try {
          await apiHistoryClear();
          state.prefs.history = [];
          renderSidebar();
          flash("已清空最近访问");
        } catch (err) {
          flash(`清空失败：${err && err.message ? err.message : err}`);
        }
      });
    }

    const searchInput = $("#search-input");
    let searchDebounce = null;
    if (searchInput) {
      searchInput.addEventListener("input", () => {
        if (searchDebounce) clearTimeout(searchDebounce);
        searchDebounce = setTimeout(runSearch, 300);
      });
      searchInput.addEventListener("keydown", (e) => {
        if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          e.preventDefault();
          moveSearchCursor(e.key === "ArrowDown" ? 1 : -1);
        } else if (e.key === "Tab") {
          e.preventDefault();
          setSearchMode(searchState.mode === "all" ? "dir" : "all");
        } else if (e.key === "Enter") {
          e.preventDefault();
          const rows = document.querySelectorAll("#search-results .search-row");
          if (searchState.cursor >= 0 && rows[searchState.cursor]) {
            const hit = rows[searchState.cursor]._hit;
            if (e.ctrlKey && hit) {
              apiReveal(hit.path).catch(() => {});
            } else if (hit) {
              openSearchHit(hit);
            }
            return;
          }
          if (searchDebounce) clearTimeout(searchDebounce);
          runSearch();
        } else if (e.key === "Escape") {
          e.preventDefault();
          closeSearch();
        }
      });
    }
    const paletteInput = $("#palette-input");
    if (paletteInput) {
      paletteInput.addEventListener("input", () => renderPalette(paletteInput.value));
      paletteInput.addEventListener("keydown", (e) => {
        if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          e.preventDefault();
          movePalette(e.key === "ArrowDown" ? 1 : -1);
        } else if (e.key === "Enter") {
          e.preventDefault();
          runPalette(paletteState.cursor);
        } else if (e.key === "Escape") {
          e.preventDefault();
          closePalette();
        }
      });
    }
    const paletteLayer = $("#palette");
    if (paletteLayer) {
      paletteLayer.addEventListener("mousedown", (e) => {
        if (e.target === paletteLayer) closePalette();
      });
    }
    for (const b of document.querySelectorAll("[data-search-mode]")) {
      b.addEventListener("click", () => {
        setSearchMode(b.dataset.searchMode);
        const input = $("#search-input");
        if (input) input.focus();
      });
    }
    const searchClose = $("#search-close");
    if (searchClose) searchClose.addEventListener("click", closeSearch);

    const renameLayer = $("#rename");
    if (renameLayer) {
      renameLayer.addEventListener("click", (e) => {
        if (e.target === renameLayer) closeRename();
      });
      renameLayer.addEventListener("keydown", (e) => {
        if (e.key === "Escape") {
          e.preventDefault();
          closeRename();
        }
      });
    }

    document.addEventListener("click", (e) => {
      const menu = $("#ctxmenu");
      if (menu && !menu.classList.contains("hidden") && !menu.contains(e.target)) {
        closeContextMenu();
      }
    });
    document.addEventListener("scroll", closeContextMenu, true);
    window.addEventListener("blur", closeContextMenu);
    setInterval(pollPendingDrops, 700);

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

    navOf(currentTab(), "left");
    loadSplit();
    initDocks();
    // 外部打开请求：恢复了上次会话时新路径开新标签，否则直接用当前标签。
    firstOpen = !session;
    setTimeout(startOpenPump, 300);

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

    // 目录自动刷新：优先用文件监视修订号（事件驱动，800ms 轮询一次数字）；
    // 监视不可用时退回目录 mtime 轮询。
    let lastStampAt = 0;
    setInterval(async () => {
      if (document.hidden) return;
      const p = getPane(activePath());
      if (p.pumping || p.error || inArchive(p.path)) return; // 压缩包内是只读快照，不监视
      try {
        const revision = await apiDirRevision(p.path);
        if (revision != null) {
          if (p.revision != null && revision !== p.revision) reloadPane(p);
          p.revision = revision;
          return;
        }
        const now = Date.now();
        if (now - lastStampAt < 2500) return;
        lastStampAt = now;
        const stamp = await apiStamp(p.path);
        if (stamp == null) return;
        if (p.stamp != null && stamp !== p.stamp) reloadPane(p);
        p.stamp = stamp;
      } catch {
        /* 目录可能已被删除或不可读，忽略这一轮 */
      }
    }, 800);

    // 方便截图/演示：URL 加 #split 直接进双栏。
    if (hash.split("&").includes("split")) toggleSplit();
  }

  boot().catch((err) => showFatal(err && err.message ? err.message : String(err)));
})();
