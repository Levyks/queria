# The Queria website

Astro and plain CSS, in the style of [sagui's website](https://levyks.github.io/sagui/).

```powershell
npm install
npm run dev      # http://localhost:4322
npm run build    # dist/; SITE_BASE=/queria for a sub-path
npm run check    # follows every link of dist/, opens every page in Chrome or Edge, and
                 # tries the queries of the home page
```

- Guides are read from `../docs`. `src/data/guides.ts` has their order.
- The queries of the home page are in `../docs/library/src/samples.rs`, and their SQL and results in
  `../docs/library/recorded`. After changing one, record them again and look at the difference:
  `RECORD=1 cargo test --workspace --test samples`.
- The compiler's messages are those of `../crates/queria-trixdb/tests/ui`.
- `src/data/measures.ts` repeats the numbers of `../README.md`.

`cargo test` compiles the samples in the guides. `.github/workflows/site.yml` builds and checks the site for every
change, and publishes it from the main branch.
