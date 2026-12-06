function main() {
  const ps = [];
  for (let i = 0; i < 10000; i++) ps.push({ px: i % 100, py: 10 + i % 7, pz: i % 13, vx: 1.0, vy: 0.0, vz: -1.0 });
  const dt = 0.016, gy = -9.8 * dt, n = ps.length;
  for (let frame = 0; frame < 500; frame++) {
    for (let i = 0; i < n; i++) {
      const p = ps[i];
      p.vy += gy;
      p.px += p.vx * dt; p.py += p.vy * dt; p.pz += p.vz * dt;
      if (p.py < 0.0) { p.py = -p.py; p.vy = -p.vy * 0.8; }
    }
  }
  let s = 0;
  for (const p of ps) s += p.px + p.py + p.pz;
  return Math.trunc(s);
}
console.log(main());
