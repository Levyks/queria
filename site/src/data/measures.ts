// Copied from README.md and docs/postgres.md of the repository, which say how to repeat them.
export type Measure = { name: string; note: string; value: string };
export const reads: Measure[] = [
  { name: 'One row by key', note: 'In a file. By hand: 2.2 µs', value: '3.1 µs' },
  { name: 'One row, inside a transaction', note: 'By hand: 0.4 µs', value: '1.3 µs' },
  { name: '10,000 rows', note: 'By hand: 1.3 ms', value: '2.0 ms' },
];
export const writes: Measure[] = [
  { name: 'Insert one row', note: 'In a file. By hand: 8.6 µs', value: '9.4 µs' },
  { name: 'Insert 10,000 rows', note: 'By hand: 4.5 ms', value: '4.4 ms' },
];
export const others: Measure[] = [
  { name: 'TrixDB, one row by key', note: 'Directly on the engine: 0.8 µs', value: '2.0 µs' },
  { name: 'MySQL, one row by key', note: 'With mysql_async, prepared before: 0.48 ms', value: '0.50 ms' },
];
