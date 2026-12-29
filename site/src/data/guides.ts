// The guides are files of the repository, read on GitHub too. This is their
// order and what each is for.
export const guides = [
  { title: 'Start', items: [
    ['getting-started', 'Your first queries', 'From an empty project to a joined query.'],
    ['from-ef-core', 'Coming from EF Core', 'LINQ and Entity Framework Core for C# and .NET, side by side.'],
    ['tables', 'Tables and migrations', 'Write SQL, generate the structs, use your own types.'],
  ] },
  { title: 'Use', items: [
    ['queries', 'Queries', 'Filters, links, joins, groups and results.'],
    ['writing', 'Insert, update and delete', 'Lists, upserts, set! and returning.'],
    ['transactions', 'Transactions', 'What runs again, locks, savepoints and errors.'],
    ['functions', 'Functions and raw SQL', 'What the database computes, and your own functions.'],
    ['testing', 'Tests', 'A database for each test.'],
  ] },
  { title: 'Databases', items: [
    ['databases', 'How they differ', 'Compare the six, and their connections.'],
    ['sqlite', 'SQLite', 'Files, settings, full-text search, how values are kept.'],
    ['trixdb', 'TrixDB', 'The one that speaks MySQL inside your program.'],
    ['postgres', 'Postgres', 'Arrays, enums, JSON, and fewer trips.'],
    ['mysql', 'MySQL', 'What MySQL does in its own way.'],
    ['sqlserver', 'SQL Server', 'Snapshots, text and its collations, encryption.'],
    ['oracle', 'Oracle', 'Names, empty text, types, and blocks of PL/SQL.'],
  ] },
  { title: 'Reference', items: [
    ['limits', 'Known limits', 'What Queria cannot do.'],
  ] },
].map((g) => ({ title: g.title, items: g.items.map(([file, title, note]) => ({ file, slug: file, title, note })) }));
