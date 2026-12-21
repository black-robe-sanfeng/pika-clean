import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { setLang } from './i18n.ts';
import { resolveTheme, THEMES } from './theme.ts';

test('首次使用、旧版主色和损坏的主题值均使用水墨竹影', () => {
  for (const value of [null, '', '#3567D6', 'unknown', 'toString', '__proto__']) {
    assert.equal(resolveTheme(value), 'ink');
  }
});

test('保存的每一种主题均可恢复', () => {
  const ids = THEMES.map(({ id }) => id);
  assert.deepEqual(ids, ['original', 'jade', 'ink', 'plum', 'ember', 'lotus', 'porcelain', 'wisteria', 'ginkgo', 'tide']);
  for (const id of ids) assert.equal(resolveTheme(id), id);
});

test('每个绘画主题都随应用提供背景和设置页缩略图', () => {
  for (const { id } of THEMES) {
    if (id === 'original') continue;
    for (const suffix of ['', '-thumb']) {
      const file = new URL(`../../public/themes/${id}-painting${suffix}.jpg`, import.meta.url);
      assert.equal(readFileSync(file).readUInt16BE(0), 0xffd8, file.pathname);
    }
  }
});

test('启动后加载词典时，主题名称随语言变化', async () => {
  const chinese = THEMES.map((theme) => theme.name());
  try {
    await setLang('en');
    THEMES.forEach((theme, index) => assert.notEqual(theme.name(), chinese[index]));
  } finally {
    await setLang('zh-Hans');
  }
});
