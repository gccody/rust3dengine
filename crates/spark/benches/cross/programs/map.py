def main():
    n = 500000
    m = {}
    for i in range(n): m[(i * 7919) % 1000003] = i
    acc = 0
    for i in range(2 * n): acc += m.get((i * 7919) % 1000003, 0)
    for i in range(0, n, 2): del m[(i * 7919) % 1000003]
    for k, v in m.items(): acc += v
    s = {}
    for i in range(100000): s["key" + str(i)] = i
    for i in range(200000): acc += s.get("key" + str(i), 0)
    return acc
print(main())
