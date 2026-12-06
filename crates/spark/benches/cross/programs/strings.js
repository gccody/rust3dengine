function main() {
  const parts = [];
  for (let i = 0; i < 200000; i++) parts.push("item" + i);
  const joined = parts.join(",");
  let total = 0;
  for (const p of joined.split(",")) { total += p.length; if (p.endsWith("7")) total += 1; }
  for (let i = 0; i < 200000; i++) { const t = `p${i}:${i * 2}`; total += t.length; }
  total += joined.replaceAll("item", "obj").length;
  total += joined.length;
  return total;
}
console.log(main());
