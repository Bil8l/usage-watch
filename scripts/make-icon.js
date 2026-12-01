/**
 * Generates assets/icon.ico (multi-size PNG-in-ICO: 16, 32, 48, 256)
 * using the clean geometric 3-bar gauge motif.
 */

const fs = require('fs');
const path = require('path');
const zlib = require('zlib');

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c ^= buf[i];
    for (let k = 0; k < 8; k++) c = (c >>> 1) ^ (0xedb88320 & -(c & 1));
  }
  return (c ^ 0xffffffff) >>> 0;
}

function makeChunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const typeBuf = Buffer.from(type, 'ascii');
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(Buffer.concat([typeBuf, data])), 0);
  return Buffer.concat([len, typeBuf, data, crcBuf]);
}

function renderIconPng(size) {
  const raw = Buffer.alloc((size * 4 + 1) * size);
  const setPx = (x, y, r, g, b, a) => {
    if (x < 0 || x >= size || y < 0 || y >= size) return;
    const i = y * (size * 4 + 1) + 1 + x * 4;
    raw[i] = r; raw[i + 1] = g; raw[i + 2] = b; raw[i + 3] = a;
  };

  const rad = Math.max(2, Math.round(size * 0.2));
  const border = Math.max(1, Math.round(size * 0.04));

  for (let y = 0; y < size; y++) {
    raw[y * (size * 4 + 1)] = 0;
    for (let x = 0; x < size; x++) {
      const dx = x < rad ? rad - x : (x >= size - rad ? x - (size - rad - 1) : 0);
      const dy = y < rad ? rad - y : (y >= size - rad ? y - (size - rad - 1) : 0);
      const dist = Math.hypot(dx, dy);
      if (dist <= rad + 0.35) {
        const isEdge = dist > rad - border || x < border || x >= size - border || y < border || y >= size - border;
        if (isEdge) setPx(x, y, 54, 60, 72, 255);
        else setPx(x, y, 17, 19, 22, 255);
      }
    }
  }

  const xStart = Math.round(size * 0.19);
  const xEnd = Math.round(size * 0.81);
  const span = xEnd - xStart;
  const barH = Math.max(2, Math.round(size * 0.13));

  const bars = [
    { yFrac: 0.22, fill: 0.92, color: [34, 197, 94] },
    { yFrac: 0.44, fill: 0.68, color: [237, 240, 245] },
    { yFrac: 0.66, fill: 0.42, color: [234, 179, 8] }
  ];

  for (const bar of bars) {
    const y0 = Math.round(size * bar.yFrac);
    const fillX = xStart + Math.round(span * bar.fill);
    for (let y = y0; y < y0 + barH; y++) {
      for (let x = xStart; x < xEnd; x++) {
        if (x < fillX) setPx(x, y, bar.color[0], bar.color[1], bar.color[2], 255);
        else setPx(x, y, 42, 47, 56, 255);
      }
    }
  }

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;

  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    makeChunk('IHDR', ihdr),
    makeChunk('IDAT', zlib.deflateSync(raw)),
    makeChunk('IEND', Buffer.alloc(0))
  ]);
}

function buildIco(sizes) {
  const images = sizes.map((s) => ({ size: s, png: renderIconPng(s) }));
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2); // ICO
  header.writeUInt16LE(images.length, 4);

  const entries = [];
  let offset = 6 + images.length * 16;
  for (const img of images) {
    const e = Buffer.alloc(16);
    e[0] = img.size >= 256 ? 0 : img.size;
    e[1] = img.size >= 256 ? 0 : img.size;
    e[2] = 0;
    e[3] = 0;
    e.writeUInt16LE(1, 4);
    e.writeUInt16LE(32, 6);
    e.writeUInt32LE(img.png.length, 8);
    e.writeUInt32LE(offset, 12);
    offset += img.png.length;
    entries.push(e);
  }
  return Buffer.concat([header, ...entries, ...images.map((i) => i.png)]);
}

const outDir = path.join(__dirname, '..', 'assets');
fs.mkdirSync(outDir, { recursive: true });
const icoPath = path.join(outDir, 'icon.ico');
fs.writeFileSync(icoPath, buildIco([16, 32, 48, 256]));
console.log('Generated', icoPath);
