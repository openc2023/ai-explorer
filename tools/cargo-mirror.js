// 本地 crates.io 稀疏镜像（明文 HTTP）。
//
// 为什么需要它：当前环境的 Schannel 无法获取凭据（SEC_E_NO_CREDENTIALS），
// cargo 的 libcurl 因此连不上 crates.io；而 node 自带 TLS 可以正常出网。
// 于是用 node 在回环上跑一个明文 HTTP 的 sparse registry：
//   cargo --HTTP--> 127.0.0.1:7788 --TLS(node)--> index.crates.io / static.crates.io
// 校验和仍由 cargo 按索引里的 cksum 验证，镜像不改内容。
//
// 用法：node tools/cargo-mirror.js   （默认 7788 端口）

const http = require("http");
const fs = require("fs");
const path = require("path");
const { Readable } = require("stream");

const PORT = Number(process.env.MIRROR_PORT || 7788);
const CACHE_DIR = path.join(__dirname, "..", ".toolchain", "mirror-cache");

let indexConfig = null;
let indexConfigAt = 0;

function log(...args) {
  console.log(new Date().toISOString().slice(11, 19), ...args);
}

async function fetchUpstream(url) {
  const res = await fetch(url, { redirect: "follow" });
  if (!res.ok) throw new Error(`upstream ${res.status} for ${url}`);
  return res;
}

async function serveIndexConfig(res) {
  if (!indexConfig || Date.now() - indexConfigAt > 60_000) {
    const r = await fetchUpstream("https://index.crates.io/config.json");
    const json = await r.json();
    json.dl = `http://127.0.0.1:${PORT}/api/v1/crates`;
    indexConfig = JSON.stringify(json);
    indexConfigAt = Date.now();
  }
  res.writeHead(200, { "content-type": "application/json" });
  res.end(indexConfig);
}

async function serveIndexFile(urlPath, res) {
  const upstream = `https://index.crates.io/${urlPath}`;
  const r = await fetchUpstream(upstream);
  const body = Buffer.from(await r.arrayBuffer());
  res.writeHead(200, {
    "content-type": "text/plain; charset=utf-8",
    "content-length": body.length,
  });
  res.end(body);
}

async function serveCrate(crate, version, res) {
  fs.mkdirSync(CACHE_DIR, { recursive: true });
  const cacheFile = path.join(CACHE_DIR, `${crate}-${version}.crate`);
  if (fs.existsSync(cacheFile)) {
    const st = fs.statSync(cacheFile);
    res.writeHead(200, { "content-type": "application/gzip", "content-length": st.size });
    fs.createReadStream(cacheFile).pipe(res);
    return;
  }
  const url = `https://static.crates.io/crates/${crate}/${crate}-${version}.crate`;
  const r = await fetchUpstream(url);
  const tmp = `${cacheFile}.part`;
  const out = fs.createWriteStream(tmp);
  await new Promise((resolve, reject) => {
    Readable.fromWeb(r.body)
      .on("error", reject)
      .pipe(out)
      .on("finish", resolve)
      .on("error", reject);
  });
  fs.renameSync(tmp, cacheFile);
  const st = fs.statSync(cacheFile);
  res.writeHead(200, { "content-type": "application/gzip", "content-length": st.size });
  fs.createReadStream(cacheFile).pipe(res);
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, `http://127.0.0.1:${PORT}`);
  const p = decodeURIComponent(url.pathname);
  try {
    if (p === "/health") {
      res.writeHead(200).end("ok");
      return;
    }
    if (p === "/index/config.json") {
      await serveIndexConfig(res);
      return;
    }
    if (p.startsWith("/index/")) {
      await serveIndexFile(p.slice("/index/".length), res);
      return;
    }
    // cargo 的默认下载约定：{dl}/{crate}/{version}/download
    const m = p.match(/^\/api\/v1\/crates\/([^/]+)\/([^/]+)\/download$/);
    if (m) {
      await serveCrate(m[1], m[2], res);
      return;
    }
    res.writeHead(404).end(`no route: ${p}`);
  } catch (e) {
    log("ERR", p, e.message);
    if (!res.headersSent) res.writeHead(502);
    res.end(`mirror error: ${e.message}`);
  }
});

server.listen(PORT, "127.0.0.1", () => {
  log(`cargo mirror on http://127.0.0.1:${PORT}/index/`);
  log(`cache: ${CACHE_DIR}`);
});
