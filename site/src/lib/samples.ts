// The queries of the home page. Tests of the repository run them and record what is read here.
import source from '../../../docs/library/src/samples.rs?raw';
import sqlite from '../../../docs/library/recorded/sqlite.txt?raw';
import postgres from '../../../docs/library/recorded/postgres.txt?raw';
import mysql from '../../../docs/library/recorded/mysql.txt?raw';
import sqlserver from '../../../docs/library/recorded/sqlserver.txt?raw';
import oracle from '../../../docs/library/recorded/oracle.txt?raw';
import results from '../../../docs/library/recorded/results.txt?raw';

// TrixDB speaks the SQL of MySQL, so it would show the same.
export const databases = [
  { id: 'sqlite', name: 'SQLite', waits: false, sql: parts(sqlite) },
  { id: 'postgres', name: 'Postgres', waits: true, sql: parts(postgres) },
  { id: 'mysql', name: 'MySQL', waits: true, sql: parts(mysql) },
  { id: 'sqlserver', name: 'SQL Server', waits: true, sql: parts(sqlserver) },
  { id: 'oracle', name: 'Oracle', waits: true, sql: parts(oracle) },
];
const found = parts(results);

/** `== name`, and lines until the next one. */
function parts(text: string) {
  return new Map(text.replaceAll('\r\n', '\n').split(/^== /m).filter(Boolean).map((part) => {
    const [name, ...lines] = part.trimEnd().split('\n');
    return [name, lines.join('\n')] as const;
  }));
}

/** What is between the marks in samples.rs, with the call that runs it. */
function rust(name: string, waits: boolean) {
  const [, call, body] = source.replaceAll('\r\n', '\n').match(new RegExp(`// \\[${name}\\] (.*)\\n([^]*?)\\n *// \\[end\\]`))!;
  const indent = body.match(/^ */)![0].length;
  const code = body.split('\n').map((line) => line.slice(indent)).join('\n');
  const end = waits ? '.await?' : '?';
  if (call === 'update') return code.replace('.update_sql(', '.update(db, ') + end;
  // After a variable it stays on the line, and in a chain it gets its own.
  return code + (code.split('\n').at(-1)!.startsWith('found') ? '' : '\n    ') + call + end;
}

/** The recorded statement is one line. This breaks it where a reader would. */
export function lines(sql: string) {
  let depth = 0;
  return sql.split('\n').map((line) => {
    if (line.startsWith('--')) return line;
    let out = '';
    for (let i = 0; i < line.length; i++) {
      depth += line[i] === '(' ? 1 : line[i] === ')' ? -1 : 0;
      const word = depth === 0 && line.slice(i).match(/^ (FROM|LEFT JOIN|WHERE|GROUP BY|HAVING|ORDER BY|LIMIT|FETCH|SET|VALUES|SELECT|AND) /);
      out += word ? (word[1] === 'AND' ? '\n ' : '\n') : '';
      if (!word || word[1] === 'AND') out += line[i];
    }
    return out;
  }).join('\n');
}

const about: [string, string, string][] = [
  ['search', 'Optional filters', 'The query is a value, so an `if` can add to it. A link to many rows becomes `EXISTS`.'],
  ['shelf', 'Follow links', 'The author comes from a join and the loans from a subquery, all in one statement. `row!` makes the struct `Shelf`.'],
  ['busy', 'Group', 'A group has its key, and functions over its rows. A field with a wrong type would not compile.'],
  ['arrivals', 'Insert a list', 'All rows or none. Each database gets them in the way that is fastest there.'],
  ['renew', 'Update', 'Each database adds 14 days in its own way. The query stays the same.'],
];
export const samples = about.map(([id, title, note]) => ({
  id, title, note,
  sync: rust(id, false),
  async: rust(id, true),
  result: /^\d+$/.test(found.get(id)!) ? `${found.get(id)} rows ${id === 'renew' ? 'changed' : 'added'}` : found.get(id)!,
}));
