import fixture.Collections;
var items:Collections = new Collections();
for each (var data:Array in [[], ["8", 3, "?", -1.5], [1, null, false, [1, 2]]]) {
    print(items.totals(data).join(","));
    print(items.labels(data, "key-"));
    print(items.describe(data));
}
var first:Function = items.counter(10);
var second:Function = items.counter(-10);
print(first(), second(), first(4), first(-2), second(8));
print(items.locate("B6 R199 ab0 xyz"));
