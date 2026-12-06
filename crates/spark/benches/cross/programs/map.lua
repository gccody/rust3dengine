local function main()
  local n = 500000
  local m = {}
  for i = 0, n - 1 do m[(i * 7919) % 1000003] = i end
  local acc = 0
  for i = 0, 2 * n - 1 do acc = acc + (m[(i * 7919) % 1000003] or 0) end
  for i = 0, n - 1, 2 do m[(i * 7919) % 1000003] = nil end
  for k, v in pairs(m) do acc = acc + v end
  local s = {}
  for i = 0, 99999 do s["key" .. i] = i end
  for i = 0, 199999 do acc = acc + (s["key" .. i] or 0) end
  return acc
end
print(string.format("%d", main()))
