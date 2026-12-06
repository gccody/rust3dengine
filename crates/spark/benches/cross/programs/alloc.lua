local function main()
  local total = 0.0
  for r = 0, 19 do
    local items = {}
    for i = 0, 199999 do items[i + 1] = { id = i, x = i * 0.5, y = r + 0.0 } end
    local s = 0.0
    for k = 1, #items do local it = items[k]; s = s + it.x + it.y + (it.id % 3) end
    total = total + s
  end
  return math.floor(total)
end
print(string.format("%d", main()))
