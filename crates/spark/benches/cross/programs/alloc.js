function main() {
  let total = 0;
  for (let r = 0; r < 20; r++) {
    const items = [];
    for (let i = 0; i < 200000; i++) items.push({ id: i, x: i * 0.5, y: r });
    let s = 0;
    for (const it of items) s += it.x + it.y + it.id % 3;
    total += s;
  }
  return Math.trunc(total);
}
console.log(main());
