local sqrt = math.sqrt
local PI = 3.141592653589793
local SM = 4 * PI * PI
local DPY = 365.24
local function B(x,y,z,vx,vy,vz,m) return {x=x,y=y,z=z,vx=vx*DPY,vy=vy*DPY,vz=vz*DPY,m=m*SM} end
local bodies = {
  {x=0,y=0,z=0,vx=0,vy=0,vz=0,m=SM},
  B(4.84143144246472090e+00,-1.16032004402742839e+00,-1.03622044471123109e-01,1.66007664274403694e-03,7.69901118419740425e-03,-6.90460016972063023e-05,9.54791938424326609e-04),
  B(8.34336671824457987e+00,4.12479856412430479e+00,-4.03523417114321381e-01,-2.76742510726862411e-03,4.99852801234917238e-03,2.30417297573763929e-05,2.85885980666130812e-04),
  B(1.28943695621391310e+01,-1.51111514016986312e+01,-2.23307578892655734e-01,2.96460137564761618e-03,2.37847173959480950e-03,-2.96589568540237556e-05,4.36624404335156298e-05),
  B(1.53796971148509165e+01,-2.59193146099879641e+01,1.79258772950371181e-01,2.68067772490389322e-03,1.62824170038242295e-03,-9.51592254519715870e-05,5.15138902046611451e-05),
}
local px, py, pz = 0, 0, 0
for _, b in ipairs(bodies) do px = px + b.vx*b.m; py = py + b.vy*b.m; pz = pz + b.vz*b.m end
bodies[1].vx = -px/SM; bodies[1].vy = -py/SM; bodies[1].vz = -pz/SM

local function advance(dt)
  local n = #bodies
  for i = 1, n do
    local bi = bodies[i]
    local ix, iy, iz, im = bi.x, bi.y, bi.z, bi.m
    local ivx, ivy, ivz = bi.vx, bi.vy, bi.vz
    for j = i + 1, n do
      local bj = bodies[j]
      local dx, dy, dz = ix - bj.x, iy - bj.y, iz - bj.z
      local d2 = dx*dx + dy*dy + dz*dz
      local mag = dt / (d2 * sqrt(d2))
      local bm = bj.m * mag
      ivx = ivx - dx*bm; ivy = ivy - dy*bm; ivz = ivz - dz*bm
      local am = im * mag
      bj.vx = bj.vx + dx*am; bj.vy = bj.vy + dy*am; bj.vz = bj.vz + dz*am
    end
    bi.vx, bi.vy, bi.vz = ivx, ivy, ivz
  end
  for i = 1, n do
    local b = bodies[i]
    b.x = b.x + dt*b.vx; b.y = b.y + dt*b.vy; b.z = b.z + dt*b.vz
  end
end

local function energy()
  local e, n = 0, #bodies
  for i = 1, n do
    local b = bodies[i]
    e = e + 0.5*b.m*(b.vx*b.vx + b.vy*b.vy + b.vz*b.vz)
    for j = i + 1, n do
      local c = bodies[j]
      local dx, dy, dz = b.x-c.x, b.y-c.y, b.z-c.z
      e = e - b.m*c.m/sqrt(dx*dx + dy*dy + dz*dz)
    end
  end
  return e
end

for s = 1, 500000 do advance(0.01) end
local e = energy() * 1e9
print(string.format("%d", e < 0 and math.ceil(e) or math.floor(e)))
