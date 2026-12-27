function sum(n) {
    var total = 0;
    for (var i = 0; i < n; ++i) {
        if (i == 3) continue;
        if (i > 10) break;
        total += i;
    }
    return total;
}

function describe(n) {
    if (n < 0) return "negative";
    if (n == 0) return "zero";
    return "positive:" + sum(n);
}

function update(data, n) {
    var key = "score";
    var before = data[key];
    data[key] = before + n;
    data.items.push(n);
    return before + ":" + data[key] + ":" + data.items.join(",");
}

var bag = { score: 0, items: [] };
for (var i = -2; i <= 15; ++i) {
    trace(describe(i));
    trace(update(bag, i));
}
trace("rffd:done");
stop();
