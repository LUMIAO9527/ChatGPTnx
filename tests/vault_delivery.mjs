import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import {runInNewContext} from 'node:vm';

const window = {};
runInNewContext(readFileSync(new URL('../src/ui/vault.js', import.meta.url), 'utf8'), {window});
const {readDelivery} = window.NXVault;
const email = 'user.demo.1a@example.com';
const password = 'Abc!#@12XY&zDemo';
const material = 'JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP';

for (const [name, input] of [
  ['full-width labels with multiple spaces', `  邮箱：${email}   G密码：${password}   2FA：${material}  `],
  ['aliases, tabs and CRLF', `Email: ${email}\tPwd： ${password}\r\nSecret: ${material}`],
  ['existing multiline labels', `账号: ${email}\n密码: ${password}\n2FA 密钥: ${material}`],
  ['legacy dashes', `${email}----${password}----${material}`],
  ['legacy pipe', `${email}|${password}|${material}`],
  ['legacy tabs', `${email}\t${password}\t${material}`],
]) {
  test(name, () => {
    const delivery = readDelivery(input);
    assert.equal(delivery.problem, '');
    assert.deepEqual({...delivery.fields}, {email, password, material});
  });
}

for (const [name, input, fields] of [
  ['partial', `邮箱：${email}\n备注：请手动核对`, {email, password:'', material:''}],
  ['unparseable', 'arbitrary text', {email:'', password:'', material:''}],
  ['duplicate', `邮箱：${email} 密码：${password} Pwd: duplicate`, {email, password, material:''}],
]) {
  test(name, () => {
    const delivery = readDelivery(input);
    assert.ok(delivery.problem);
    assert.equal(delivery.original, input);
    assert.deepEqual({...delivery.fields}, fields);
  });
}
