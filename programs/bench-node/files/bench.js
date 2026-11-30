// Workloads for comparing emulation and acceleration: calls, arrays,
// strings and regular expressions, timed with performance.now(). Run with
// V8's JIT and with --jitless (V8's interpreter only).
const mode = process.execArgv.includes('--jitless') ? 'jitless' : 'jit';

function time(name, f) {
  const t0 = performance.now();
  const check = f();
  const ms = (performance.now() - t0).toFixed(1);
  console.log(`${mode.padEnd(8)}${name.padEnd(8)} ${ms.padStart(8)} ms  (check ${check})`);
}

time('fib', () => {
  const fib = (n) => (n < 2 ? n : fib(n - 1) + fib(n - 2));
  return fib(27);
});

time('sort', () => {
  const t = [];
  let x = 12345;
  for (let i = 0; i < 200000; i++) {
    x = (Math.imul(x, 1103515245) + 12345) & 0x7fffffff;
    t.push(x);
  }
  t.sort((a, b) => a - b);
  return t[0];
});

time('strings', () => {
  const parts = [];
  for (let i = 1; i <= 100000; i++) parts.push(`${String(i).padStart(5, '0')}:${'x'.repeat(i % 7)}`);
  const s = parts.join(',');
  return (s.match(/\d+:x+/g) || []).length;
});
