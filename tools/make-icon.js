// 生成一个最小可用的 64×64 Windows .ico（32 位 BMP DIB，无压缩）。
// 用途：tauri-build 在 Windows 上需要图标资源；先给一个占位图标，避免构建失败。
const fs = require("fs");
const path = require("path");

const S = 64;
const px = Buffer.alloc(S * S * 4);

function set(x, y, r, g, b) {
  // 图像在 ICO 里是自下而上的 BGRA，这里先按自上而下写，最后整体翻转。
  const i = (y * S + x) * 4;
  px[i] = b;
  px[i + 1] = g;
  px[i + 2] = r;
  px[i + 3] = 255;
}

// 底色：深蓝黑渐变
for (let y = 0; y < S; y++) {
  for (let x = 0; x < S; x++) {
    const t = (x + y) / (2 * S);
    set(x, y, Math.round(12 + 8 * t), Math.round(16 + 14 * t), Math.round(24 + 30 * t));
  }
}
// 文件夹形状：背板 + 前板
const inRect = (x, y, x0, y0, x1, y1) => x >= x0 && x < x1 && y >= y0 && y < y1;
for (let y = 0; y < S; y++) {
  for (let x = 0; x < S; x++) {
    if (inRect(x, y, 14, 20, 30, 26)) set(x, y, 96, 165, 250);
    if (inRect(x, y, 14, 24, 50, 46)) set(x, y, 59, 130, 246);
    if (inRect(x, y, 16, 28, 48, 44)) set(x, y, 15, 23, 42);
    if (inRect(x, y, 20, 32, 26, 34)) set(x, y, 147, 197, 253);
    if (inRect(x, y, 20, 36, 38, 38)) set(x, y, 147, 197, 253);
  }
}

// 上下翻转（ICO DIB 要求 bottom-up）
const flipped = Buffer.alloc(S * S * 4);
for (let y = 0; y < S; y++) {
  px.copy(flipped, (S - 1 - y) * S * 4, y * S * 4, (y + 1) * S * 4);
}

const andMaskRow = Math.ceil(S / 32) * 4;
const andMask = Buffer.alloc(andMaskRow * S, 0);

const dib = Buffer.alloc(40);
dib.writeUInt32LE(40, 0);
dib.writeInt32LE(S, 4);
dib.writeInt32LE(S * 2, 8);
dib.writeUInt16LE(1, 12);
dib.writeUInt16LE(32, 14);
dib.writeUInt32LE(0, 16);
dib.writeUInt32LE(flipped.length + andMask.length, 20);

const image = Buffer.concat([dib, flipped, andMask]);

const header = Buffer.alloc(6);
header.writeUInt16LE(0, 0);
header.writeUInt16LE(1, 2);
header.writeUInt16LE(1, 4);

const entry = Buffer.alloc(16);
entry.writeUInt8(S, 0);
entry.writeUInt8(S, 1);
entry.writeUInt8(0, 2);
entry.writeUInt8(0, 3);
entry.writeUInt16LE(1, 4);
entry.writeUInt16LE(32, 6);
entry.writeUInt32LE(image.length, 8);
entry.writeUInt32LE(22, 12);

const outDir = path.join(__dirname, "..", "apps", "desktop", "src-tauri", "icons");
fs.mkdirSync(outDir, { recursive: true });
const outFile = path.join(outDir, "icon.ico");
fs.writeFileSync(outFile, Buffer.concat([header, entry, image]));
console.log("wrote", outFile, fs.statSync(outFile).size, "bytes");
