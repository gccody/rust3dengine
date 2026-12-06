local function main()
  local n = 5000000
  local flags = {}
  for i = 1, n do flags[i] = true end
  flags[1] = false
  local i = 2
  while i * i <= n do
    if flags[i] then for j = i * i, n, i do flags[j] = false end end
    i = i + 1
  end
  local count = 0
  for k = 1, n do if flags[k] then count = count + 1 end end
  return count
end
print(main())
