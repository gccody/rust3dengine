def main():
    parts = []
    for i in range(200000): parts.append("item" + str(i))
    joined = ",".join(parts)
    total = 0
    for p in joined.split(","):
        total += len(p)
        if p.endswith("7"): total += 1
    for i in range(200000):
        t = f"p{i}:{i * 2}"
        total += len(t)
    total += len(joined.replace("item", "obj"))
    total += len(joined)
    return total
print(main())
