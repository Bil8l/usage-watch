/**
 * Generates a crisp minimal geometric 32x32 RGBA PNG icon buffer in pure Node (zlib)
 * for the System Tray and window icon — zero external binary asset dependencies.
 * Visual motif: three stacked horizontal meter bars inside a dark rounded square.
 */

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

function createTrayIconPng(accentHex = '#22C55E') {
  const w = 32;
  const h = 32;
  const raw = Buffer.alloc((w * 4 + 1) * h);

  const hex = accentHex.replace('#', '');
  const ar = parseInt(hex.slice(0, 2), 16) || 34;
  const ag = parseInt(hex.slice(2, 4), 16) || 197;
  const ab = parseInt(hex.slice(4, 6), 16) || 94;

  const setPixel = (x, y, r, g, b, a) => {
    if (x < 0 || x >= w || y < 0 || y >= h) return;
    const idx = y * (w * 4 + 1) + 1 + x * 4;
    raw[idx] = r;
    raw[idx + 1] = g;
    raw[idx + 2] = b;
    raw[idx + 3] = a;
  };

  // Rounded dark square badge (radius 6)
  const rad = 6;
  for (let y = 0; y < h; y++) {
    raw[y * (w * 4 + 1)] = 0; // filter type None
    for (let x = 0; x < w; x++) {
      const dx = x < rad ? rad - x : (x >= w - rad ? x - (w - rad - 1) : 0);
      const dy = y < rad ? rad - y : (y >= h - rad ? y - (h - rad - 1) : 0);
      const dist = Math.hypot(dx, dy);
      if (dist <= rad + 0.3) {
        const isBorder = dist > rad - 1.1 || x === 0 || x === w - 1 || y === 0 || y === h - 1;
        if (isBorder) {
          setPixel(x, y, 54, 60, 72, 255);
        } else {
          setPixel(x, y, 18, 21, 26, 255);
        }
      }
    }
  }

  // Three crisp horizontal gauge bars representing live quota levels
  const bars = [
    { y0: 7, y1: 11, fillEnd: 25, color: [ar, ag, ab] },
    { y0: 14, y1: 18, fillEnd: 20, color: [237, 240, 245] },
    { y0: 21, y1: 25, fillEnd: 14, color: [155, 163, 176] }
  ];

  for (const bar of bars) {
    for (let y = bar.y0; y < bar.y1; y++) {
      for (let x = 6; x < 26; x++) {
        if (x < bar.fillEnd) {
          setPixel(x, y, bar.color[0], bar.color[1], bar.color[2], 255);
        } else {
          setPixel(x, y, 42, 47, 56, 255);
        }
      }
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
