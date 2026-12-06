def main():
    n = 5000000
    flags = []
    for i in range(n + 1): flags.append(True)
    flags[0] = flags[1] = False
    i = 2
    while i * i <= n:
        if flags[i]:
            for j in range(i * i, n + 1, i): flags[j] = False
        i += 1
    count = 0
    for k in range(n + 1):
        if flags[k]: count += 1
    return count
print(main())
