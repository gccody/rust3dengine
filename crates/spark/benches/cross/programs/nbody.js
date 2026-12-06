const PI = 3.141592653589793, SM = 4 * PI * PI, DPY = 365.24;
const B = (x,y,z,vx,vy,vz,m) => ({x,y,z,vx:vx*DPY,vy:vy*DPY,vz:vz*DPY,m:m*SM});
function main() {
  const bodies = [B(0,0,0,0,0,0,1),
    B(4.84143144246472090e+00,-1.16032004402742839e+00,-1.03622044471123109e-01,1.66007664274403694e-03,7.69901118419740425e-03,-6.90460016972063023e-05,9.54791938424326609e-04),
    B(8.34336671824457987e+00,4.12479856412430479e+00,-4.03523417114321381e-01,-2.76742510726862411e-03,4.99852801234917238e-03,2.30417297573763929e-05,2.85885980666130812e-04),
    B(1.28943695621391310e+01,-1.51111514016986312e+01,-2.23307578892655734e-01,2.96460137564761618e-03,2.37847173959480950e-03,-2.96589568540237556e-05,4.36624404335156298e-05),
    B(1.53796971148509165e+01,-2.59193146099879641e+01,1.79258772950371181e-01,2.68067772490389322e-03,1.62824170038242295e-03,-9.51592254519715870e-05,5.15138902046611451e-05)];
  let px = 0, py = 0, pz = 0;
  for (const b of bodies) { px += b.vx*b.m; py += b.vy*b.m; pz += b.vz*b.m; }
  bodies[0].vx = -px/SM; bodies[0].vy = -py/SM; bodies[0].vz = -pz/SM;
  const n = bodies.length, dt = 0.01;
  for (let s = 0; s < 500000; s++) {
    for (let i = 0; i < n; i++) {
      const bi = bodies[i];
      const ix = bi.x, iy = bi.y, iz = bi.z, im = bi.m;
      let ivx = bi.vx, ivy = bi.vy, ivz = bi.vz;
      for (let j = i + 1; j < n; j++) {
        const bj = bodies[j];
        const dx = ix - bj.x, dy = iy - bj.y, dz = iz - bj.z;
        const d2 = dx*dx + dy*dy + dz*dz;
        const mag = dt / (d2 * Math.sqrt(d2));
        const bm = bj.m * mag;
        ivx -= dx*bm; ivy -= dy*bm; ivz -= dz*bm;
        const am = im * mag;
        bj.vx += dx*am; bj.vy += dy*am; bj.vz += dz*am;
      }
      bi.vx = ivx; bi.vy = ivy; bi.vz = ivz;
    }
    for (const b of bodies) { b.x += dt*b.vx; b.y += dt*b.vy; b.z += dt*b.vz; }
  }
  let e = 0;
  for (let i = 0; i < n; i++) {
    const b = bodies[i];
    e += 0.5*b.m*(b.vx*b.vx + b.vy*b.vy + b.vz*b.vz);
    for (let j = i + 1; j < n; j++) {
      const c = bodies[j];
      const dx = b.x-c.x, dy = b.y-c.y, dz = b.z-c.z;
      e -= b.m*c.m/Math.sqrt(dx*dx + dy*dy + dz*dz);
    }
  }
  return Math.trunc(e * 1e9);
}
console.log(main());
