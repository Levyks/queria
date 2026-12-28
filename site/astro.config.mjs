import { defineConfig } from 'astro/config';
import { unified } from '@astrojs/markdown-remark';
import { guideLinks } from './scripts/guide-links.mjs';
import { codeLight, codeDark } from './src/lib/code-theme.mjs';

const base = process.env.SITE_BASE ?? '/';

export default defineConfig({
  site: 'https://levyks.github.io',
  base,
  devToolbar: { enabled: false },
  markdown: {
    processor: unified({ remarkPlugins: [[guideLinks, { base }]] }),
    shikiConfig: { themes: { light: codeLight, dark: codeDark }, defaultColor: false },
  },
  // The guides and the samples are in the folder above.
  vite: { server: { fs: { allow: ['..'] } } },
});
