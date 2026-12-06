function main() {
  const n = 500000; const m = new Map();
  for (let i = 0; i < n; i++) m.set((i * 7919) % 1000003, i);
  let acc = 0;
  for (let i = 0; i < 2 * n; i++) acc += m.get((i * 7919) % 1000003) ?? 0;
  for (let i = 0; i < n; i += 2) m.delete((i * 7919) % 1000003);
  for (const [k, v] of m) acc += v;
  const s = new Map();
  for (let i = 0; i < 100000; i++) s.set("key" + i, i);
  for (let i = 0; i < 200000; i++) acc += s.get("key" + i) ?? 0;
  return acc;
}
console.log(main());
