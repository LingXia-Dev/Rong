export { GITHUB, blob } from './repo.mjs';
export type Lang = 'en' | 'zh';

const BASE = import.meta.env.BASE_URL.replace(/\/$/, '');

/** A path of this site, under the address it is built for and in the reader's language. */
export const to = (lang: Lang, path = '/') => `${BASE}${lang === 'zh' ? '/zh' : ''}${path}`;
export const asset = (path: string) => `${BASE}${path}`;
