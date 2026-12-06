local function main()
  local parts = {}
  for i = 0, 199999 do parts[#parts + 1] = "item" .. i end
  local joined = table.concat(parts, ",")
  local total = 0
  for p in string.gmatch(joined, "[^,]+") do
    total = total + #p
    if p:sub(-1) == "7" then total = total + 1 end
  end
  for i = 0, 199999 do
    local t = string.format("p%d:%d", i, i * 2)
    total = total + #t
  end
  total = total + #(joined:gsub("item", "obj"))
  total = total + #joined
  return total
end
print(main())
