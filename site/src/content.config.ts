import { defineCollection } from 'astro:content';
import { glob } from 'astro/loaders';
import { folder, slug } from '../scripts/guide-links.mjs';

export const collections = {
  guides: defineCollection({
    loader: glob({ pattern: '*.md', base: `../${folder}`, generateId: ({ entry }) => slug(entry.replace(/\.md$/, '')) }),
  }),
};
