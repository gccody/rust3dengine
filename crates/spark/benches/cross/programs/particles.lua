local function main()
  local ps = {}
  for i = 0, 9999 do
    local f = i + 0.0
    ps[#ps + 1] = { px = f % 100.0, py = 10.0 + f % 7.0, pz = f % 13.0, vx = 1.0, vy = 0.0, vz = -1.0 }
  end
  local dt = 0.016
  local gy = -9.8 * dt
  local n = #ps
  for frame = 1, 500 do
    for i = 1, n do
      local p = ps[i]
      p.vy = p.vy + gy
      p.px = p.px + p.vx * dt; p.py = p.py + p.vy * dt; p.pz = p.pz + p.vz * dt
      if p.py < 0.0 then p.py = -p.py; p.vy = -p.vy * 0.8 end
    end
  end
  local s = 0.0
  for i = 1, n do local p = ps[i]; s = s + p.px + p.py + p.pz end
  return math.floor(s)
end
print(string.format("%d", main()))
