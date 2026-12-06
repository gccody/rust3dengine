function main() {
  const n = 5000000; const flags = [];
  for (let i = 0; i <= n; i++) flags.push(true);
  flags[0] = flags[1] = false;
  for (let i = 2; i * i <= n; i++) if (flags[i]) for (let j = i * i; j <= n; j += i) flags[j] = false;
  let count = 0;
  for (let k = 0; k <= n; k++) if (flags[k]) count++;
  return count;
}
console.log(main());
