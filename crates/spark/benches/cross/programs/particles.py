class P:
    __slots__ = ("px", "py", "pz", "vx", "vy", "vz")
    def __init__(s, px, py, pz, vx, vy, vz):
        s.px, s.py, s.pz, s.vx, s.vy, s.vz = px, py, pz, vx, vy, vz
def main():
    ps = []
    for i in range(10000):
        f = float(i)
        ps.append(P(f % 100.0, 10.0 + f % 7.0, f % 13.0, 1.0, 0.0, -1.0))
    dt = 0.016; gy = -9.8 * dt
    for frame in range(500):
        for p in ps:
            p.vy += gy
            p.px += p.vx * dt; p.py += p.vy * dt; p.pz += p.vz * dt
            if p.py < 0.0:
                p.py = -p.py; p.vy = -p.vy * 0.8
    s = 0.0
    for p in ps: s += p.px + p.py + p.pz
    return int(s)
print(main())
