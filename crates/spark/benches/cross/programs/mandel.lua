local function main()
  local w, h, count = 800, 800, 0
  for py = 0, h - 1 do
    local ci = 2.0 * py / h - 1.0
    for px = 0, w - 1 do
      local cr = 2.5 * px / w - 2.0
      local zr, zi, i, inside = 0.0, 0.0, 0, true
      while i < 100 do
        local zr2, zi2 = zr * zr, zi * zi
        if zr2 + zi2 > 4.0 then inside = false break end
        zi = 2.0 * zr * zi + ci
        zr = zr2 - zi2 + cr
        i = i + 1
      end
      if inside then count = count + 1 end
    end
  end
  return count
end
print(main())
