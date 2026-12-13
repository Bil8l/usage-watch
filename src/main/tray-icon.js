// Shared, resolution-independent artwork for the Windows executable and live tray.
const zlib = require('zlib');

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c ^= buf[i];
    for (let k = 0; k < 8; k++) {
      c = (c >>> 1) ^ (0xedb88320 & -(c & 1));
    }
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

function createTrayIconPng(accentHex = '#70EBC0', size = 32) {
  const w = size;
  const h = size;
  const raw = Buffer.alloc((w * 4 + 1) * h);
  const accent = [1, 3, 5].map(i => parseInt(accentHex.slice(i, i + 2), 16));
  const strokes = [[3, 18, 1.5, -6, .65], [10, 18, 3.5, -14, 1], [17, 18, 2.5, -10, .85]];
  const scale = size / 30;
  // Analytic distance to each rounded stroke, in the same 24-unit space as the title bar.
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const px = (x + .5) / scale - 3;
      const py = (y + .5) / scale - 3;
      const radius = Math.hypot(Math.max(0, Math.abs(px - 12) - 7), Math.max(0, Math.abs(py - 12) - 7));
      const alpha = Math.max(0, Math.min(1, (8 - radius) * scale + .5));
      const i = y * (size * 4 + 1) + 1 + x * 4;
      let coverage = 0;
      for (const [sx, sy, dx, dy, opacity] of strokes) {
        const t = Math.max(0, Math.min(1, ((px - sx) * dx + (py - sy) * dy) / (dx * dx + dy * dy)));
        const distance = Math.hypot(px - sx - t * dx, py - sy - t * dy);
        coverage = Math.max(coverage, opacity * Math.min(1, (2.1 - distance) * scale + .5));
      }
      const edge = Math.min(1, Math.max(0, radius - 7));
      const bg = [17 + 22 * edge, 22 + 26 * edge, 30 + 32 * edge];
      for (let c = 0; c < 3; c++) raw[i + c] = Math.round(bg[c] + coverage * (accent[c] - bg[c]));
      raw[i + 3] = Math.round(255 * alpha);
    }
  }

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const signature = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
  const idat = zlib.deflateSync(raw);
  return Buffer.concat([
    signature,
    makeChunk('IHDR', ihdr),
    makeChunk('IDAT', idat),
    makeChunk('IEND', Buffer.alloc(0))
  ]);
}

module.exports = { createTrayIconPng };
