function main() {
  const w = 800, h = 800; let count = 0;
  for (let py = 0; py < h; py++) {
    const ci = 2.0 * py / h - 1.0;
    for (let px = 0; px < w; px++) {
      const cr = 2.5 * px / w - 2.0;
      let zr = 0.0, zi = 0.0, i = 0, inside = true;
      while (i < 100) {
        const zr2 = zr * zr, zi2 = zi * zi;
        if (zr2 + zi2 > 4.0) { inside = false; break; }
        zi = 2.0 * zr * zi + ci;
        zr = zr2 - zi2 + cr;
        i++;
      }
      if (inside) count++;
    }
  }
  return count;
}
console.log(main());
