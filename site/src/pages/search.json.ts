import { getCollection, render } from 'astro:content';
import { guides } from '../data/guides';
import { url } from '../lib/url';

export async function GET() {
  const all = await getCollection('guides');
  const found: { title: string; where: string; href: string; words: string }[] = [];
  found.push({ title: 'Speed', where: 'Page', href: url('performance/'), words: 'performance benchmark fast microseconds' });
  for (const item of guides.flatMap((g) => g.items)) {
    found.push({ title: item.title, where: 'Guide', href: url(`guides/${item.slug}/`), words: item.note.toLowerCase() });
    const { headings } = await render(all.find((e) => e.id === item.slug)!);
    for (const h of headings) if (h.depth === 2 || h.depth === 3)
      found.push({ title: h.text, where: item.title, href: url(`guides/${item.slug}/#${h.slug}`), words: '' });
  }
  return new Response(JSON.stringify(found), { headers: { 'Content-Type': 'application/json' } });
}
