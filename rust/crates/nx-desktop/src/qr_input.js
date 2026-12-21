// Decode in the trusted desktop page. Images never cross the RPC boundary.
const chooseImages = multiple => new Promise(resolve => {
  const input = document.createElement('input');
  input.type = 'file';
  input.multiple = multiple;
  input.accept = 'image/png,image/jpeg,image/webp,image/bmp';
  input.onchange = () => resolve(Array.from(input.files));
  input.oncancel = () => resolve([]);
  input.click();
});
async function qrText(blob) {
  if (!blob || blob.size > 12 * 1024 * 1024) throw new Error('图片过大');
  const image = await createImageBitmap(blob);
  try {
    const {width, height} = image;
    if (width * height > 16000000) throw new Error('图片尺寸过大');
    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext('2d', {willReadFrequently:true});
    ctx.drawImage(image, 0, 0);
    const code = window.jsQR(ctx.getImageData(0, 0, width, height).data, width, height);
    if (!code || !/^otpauth(-migration)?:\/\//i.test(code.data))
      throw new Error('未识别到验证器二维码');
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
          const item = items.find(i => i.types.includes('image/png'));
          if (item) image = await item.getType('image/png');
        } catch (_) { /* Ctrl+V is also supported. */ }
      }
      if (!image) throw new Error('请复制二维码后按 Ctrl+V 粘贴');
      files = [image];
    } else files = await chooseImages(method === 'authenticator_choose');
    if (!files.length) return {ok:true, cancelled:true};
    if (files.length > 50) throw new Error('最多选择 50 张图片');
    const uris = [];
    for (const file of files) uris.push(await qrText(file));
    return submit({email, uris});
  };
}

const readAgentUsage = api.read_agent_usage;
api.read_agent_usage = async (...args) => {
  let report = await readAgentUsage(...args);
  for (let poll = 0; report?.scanning && poll < 240; poll++) {
    await new Promise(resolve => setTimeout(resolve, 250));
    args[3] = false;
    report = await readAgentUsage(...args);
  }
  return report;
};
