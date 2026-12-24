// Decode in the trusted desktop page. Images never cross the RPC boundary.
const qrError = code => Object.assign(new Error(code), {code});
const chooseImages = multiple => new Promise((resolve, reject) => {
  const input = document.createElement('input');
  input.type = 'file';
  input.multiple = multiple;
  input.accept = 'image/png,image/jpeg,image/webp,image/bmp';
  input.onchange = () => resolve(Array.from(input.files || []));
  input.oncancel = () => resolve([]);
  try {
    if (typeof input.showPicker === 'function') input.showPicker();
    else input.click();
  }
  catch (_) { reject(qrError('qr_picker_failed')); }
});
async function qrText(blob) {
  if (!blob) throw qrError('qr_invalid_image');
  if (blob.size > 12 * 1024 * 1024) throw qrError('qr_image_too_large');
  const image = await createImageBitmap(blob).catch(() => { throw qrError('qr_invalid_image'); });
  try {
    const {width, height} = image;
    if (width * height > 16000000) throw qrError('qr_image_too_large');
    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext('2d', {willReadFrequently:true});
    ctx.drawImage(image, 0, 0);
    const code = window.jsQR(ctx.getImageData(0, 0, width, height).data, width, height);
    if (!code || !/^otpauth(-migration)?:\/\//i.test(code.data))
      throw qrError('qr_not_recognized');
    return code.data;
  } finally { image.close(); }
}
for (const method of ['authenticator_choose', 'mfa_choose', 'mfa_clipboard']) {
  const submit = method === 'authenticator_choose' ? api.authenticator_preview : api[method];
  api[method] = async ({email, image} = {}) => {
    let files;
    if (method === 'mfa_clipboard') {
      if (!image) {
        try {
          const items = await navigator.clipboard.read();
          const item = items.find(i => i.types.some(type => type.startsWith('image/')));
          if (item) image = await item.getType(item.types.find(type => type.startsWith('image/')));
        } catch (_) { throw qrError('qr_clipboard_denied'); }
      }
      if (!image) throw qrError('qr_clipboard_empty');
      files = [image];
    } else files = await chooseImages(method === 'authenticator_choose');
    if (!files.length) return {ok:true, cancelled:true};
    if (files.length > 50) throw qrError('qr_too_many');
    const uris = [];
    for (const file of files) uris.push(await qrText(file));
    return submit({email, uris});
  };
}
