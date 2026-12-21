import { t } from './i18n.ts';

/** 两个窗口在词典加载前就要恢复主题，名称等到渲染时再翻译。 */
export const THEMES = [
  { id: 'original', name: () => t('原皮肤') },
  { id: 'jade', name: () => t('青绿山水') },
  { id: 'ink', name: () => t('水墨竹影') },
  { id: 'plum', name: () => t('朱砂梅韵') },
  { id: 'ember', name: () => t('玄金祥云') },
  { id: 'lotus', name: () => t('敦煌莲华') },
  { id: 'porcelain', name: () => t('青花瓷') },
  { id: 'wisteria', name: () => t('紫藤烟雨') },
  { id: 'ginkgo', name: () => t('金秋银杏') },
  { id: 'tide', name: () => t('月夜沧海') },
] as const;
export type ThemeId = (typeof THEMES)[number]['id'];

export function resolveTheme(value: string | null): ThemeId {
  return THEMES.find(({ id }) => id === value)?.id ?? 'ink';
}

export function currentTheme(): ThemeId {
  try {
    return resolveTheme(localStorage.getItem('theme'));
  } catch {
    return 'ink';
  }
}

export function applyTheme(id: ThemeId) {
  document.documentElement.dataset.theme = id;
  // 旧版本的自定义主色不再覆盖主题的配色。
  document.documentElement.style.removeProperty('--accent');
}

export function setTheme(id: ThemeId) {
  // 保存失败时由调用方提示，避免显示成功却在重启后丢失。
  localStorage.setItem('theme', id);
  applyTheme(id);
}
