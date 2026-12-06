import math
PI = 3.141592653589793; SM = 4 * PI * PI; DPY = 365.24
class Body:
    __slots__ = ("x","y","z","vx","vy","vz","m")
    def __init__(s, x, y, z, vx, vy, vz, m):
        s.x, s.y, s.z, s.vx, s.vy, s.vz, s.m = x, y, z, vx*DPY, vy*DPY, vz*DPY, m*SM
def main():
    bodies = [Body(0,0,0,0,0,0,1),
      Body(4.84143144246472090e+00,-1.16032004402742839e+00,-1.03622044471123109e-01,1.66007664274403694e-03,7.69901118419740425e-03,-6.90460016972063023e-05,9.54791938424326609e-04),
      Body(8.34336671824457987e+00,4.12479856412430479e+00,-4.03523417114321381e-01,-2.76742510726862411e-03,4.99852801234917238e-03,2.30417297573763929e-05,2.85885980666130812e-04),
      Body(1.28943695621391310e+01,-1.51111514016986312e+01,-2.23307578892655734e-01,2.96460137564761618e-03,2.37847173959480950e-03,-2.96589568540237556e-05,4.36624404335156298e-05),
      Body(1.53796971148509165e+01,-2.59193146099879641e+01,1.79258772950371181e-01,2.68067772490389322e-03,1.62824170038242295e-03,-9.51592254519715870e-05,5.15138902046611451e-05)]
    px = py = pz = 0.0
    for b in bodies: px += b.vx*b.m; py += b.vy*b.m; pz += b.vz*b.m
    bodies[0].vx = -px/SM; bodies[0].vy = -py/SM; bodies[0].vz = -pz/SM
    n = len(bodies); sqrt = math.sqrt; dt = 0.01
    for _ in range(500000):
        for i in range(n):
            bi = bodies[i]
            ix, iy, iz, im = bi.x, bi.y, bi.z, bi.m
            ivx, ivy, ivz = bi.vx, bi.vy, bi.vz
            for j in range(i + 1, n):
                bj = bodies[j]
                dx = ix - bj.x; dy = iy - bj.y; dz = iz - bj.z
                d2 = dx*dx + dy*dy + dz*dz
                mag = dt / (d2 * sqrt(d2))
                bm = bj.m * mag
                ivx -= dx*bm; ivy -= dy*bm; ivz -= dz*bm
                am = im * mag
                bj.vx += dx*am; bj.vy += dy*am; bj.vz += dz*am
            bi.vx, bi.vy, bi.vz = ivx, ivy, ivz
        for b in bodies:
            b.x += dt*b.vx; b.y += dt*b.vy; b.z += dt*b.vz
    e = 0.0
    for i in range(n):
        b = bodies[i]
        e += 0.5*b.m*(b.vx*b.vx + b.vy*b.vy + b.vz*b.vz)
        for j in range(i+1, n):
            c = bodies[j]
            dx, dy, dz = b.x-c.x, b.y-c.y, b.z-c.z
            e -= b.m*c.m/sqrt(dx*dx + dy*dy + dz*dz)
    return int(e * 1e9)
print(main())
