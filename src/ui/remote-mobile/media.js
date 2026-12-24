const CHUNK = 48 * 1024;
export const FRAME_BYTES = 1536 * 1024;
const HEADER = 34;
export const fragmentsProtocol = 'frame-v1';

// The same records run over the LAN socket, relay media socket and direct channel.
export function frameFragments(accept) {
  let pending, timer, latest;
  function clear() {
    clearTimeout(timer);
    pending = undefined;
  }
  function push(buffer) {
    if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < 4) return;
    const data = new DataView(buffer);
    if (data.getUint32(0) !== 0x4e584631) {
      return { buffer };
    }
    if (data.byteLength <= HEADER || data.byteLength > HEADER + CHUNK) return;
    const id = [4, 12, 20].map(offset => data.getUint32(offset) * 2 ** 32 + data.getUint32(offset + 4));
    const [mediaEpoch, epoch, frameId] = id;
    if (!id.every(n => Number.isSafeInteger(n) && n > 0) || !accept(mediaEpoch, epoch)) return;
    const total = data.getUint32(28), index = data.getUint16(32), start = index * CHUNK;
    if (total < 5 || total > FRAME_BYTES || start >= total ||
        data.byteLength !== HEADER + Math.min(CHUNK, total - start)) return;
    const order = latest ? mediaEpoch - latest[0] || epoch - latest[1] || frameId - latest[2] : 1;
    if (order < 0) return;
    if (order > 0) {
      clear();
      latest = id;
      if (index !== 0) return;
      pending = { bytes: new Uint8Array(total), next: 0 };
      timer = setTimeout(clear, 1000);
    }
    if (!pending || pending.bytes.length !== total || index !== pending.next) return;
    pending.bytes.set(new Uint8Array(buffer, HEADER), start);
    pending.next++;
    if (start + CHUNK < total) return;
    clearTimeout(timer);
    const result = { buffer: pending.bytes.buffer, mediaEpoch, epoch, frameId };
    pending = undefined;
    return result;
  }
  function current(mediaEpoch, epoch, frameId) {
    return latest?.[0] === mediaEpoch && latest[1] === epoch && latest[2] === frameId;
  }
  return { push, clear, current };
}

// Store one decoded whole-window raster and one matching source-coordinate patch.
// The visible canvas lives inside the transformed plane, but covers only its visible part.
export function physicalPicture(canvas) {
  let base, patch, layout;
  function reset() {
    base = patch = layout = undefined;
    canvas.removeAttribute('style');
  }
  function render() {
    if (!layout || !base) return;
    const { rect: [l, t, r, b], physical } = layout;
    const w = r - l, h = b - t;
    if (w <= 0 || h <= 0) return;
    const [width, height] = physical;
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    Object.assign(canvas.style, { left: l * 100 + '%', top: t * 100 + '%',
      width: w * 100 + '%', height: h * 100 + '%' });
    const context = canvas.getContext('2d');
    context.clearRect(0, 0, width, height);
    context.drawImage(base, l * base.width, t * base.height, w * base.width, h * base.height,
      0, 0, width, height);
    if (patch) {
      const { raster, region: [x, y, rw, rh] } = patch;
      context.drawImage(raster, (x - l) / w * width, (y - t) / h * height,
        rw / w * width, rh / h * height);
    }
  }
  function viewport(next, changed) {
    layout = next;
    if (changed) {
      patch = undefined;
      render();
    }
  }
  function draw(meta, image) {
    if (meta.image?.kind === 'repeat') return;
    const [l, t, w, h] = meta.contentRect || [0, 0, image.width, image.height];
    const roi = meta.image?.roi;
    if (roi && !base) return;
    const [sw, sh] = meta.size;
    const raster = roi ? patch?.raster ?? document.createElement('canvas') : base ?? document.createElement('canvas');
    if (raster.width !== w || raster.height !== h) { raster.width = w; raster.height = h; }
    raster.getContext('2d').drawImage(image, l, t, w, h, 0, 0, w, h);
    if (roi) {
      const [x, y, rw, rh] = roi;
      patch = { raster, region: [x / sw, y / sh, rw / sw, rh / sh] };
    } else {
      base = raster;
      patch = undefined;
    }
    render();
  }
  return { reset, viewport, draw, base: () => base };
}
