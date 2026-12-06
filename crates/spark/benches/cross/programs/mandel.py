def main():
    w = h = 800
    count = 0
    for py in range(h):
        ci = 2.0 * py / h - 1.0
        for px in range(w):
            cr = 2.5 * px / w - 2.0
            zr = zi = 0.0
            i = 0
            inside = True
            while i < 100:
                zr2 = zr * zr; zi2 = zi * zi
                if zr2 + zi2 > 4.0:
                    inside = False; break
                zi = 2.0 * zr * zi + ci
                zr = zr2 - zi2 + cr
                i += 1
            if inside: count += 1
    return count
print(main())
