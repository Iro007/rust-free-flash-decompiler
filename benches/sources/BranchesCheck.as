import fixture.Branches;

var subject:Branches = new Branches();
print(subject.readOrFail({value: 41}), subject.readOrFail(null));
print(subject.numeric("5"), subject.numeric("bad"), subject.numeric(null), subject.numeric(-1.5));
print(subject.score([]), subject.score(["second", "first", "third", "second"]));
print(subject.walk([6, 3, 7]), subject.walk([]));
for each (var n:int in [-3, 0, 1, 3, 5, 8, 12, 30]) {
    print(n, subject.skip(n), subject.step(n), subject.postfix(n));
    try {
        print(subject.cleanup(n));
    } catch (e:Error) {
        print(e.message);
    }
    print(subject.resolve(n), subject.read());
}
for each (var key:String in ["", "item", "left", "right", "ITEM"]) {
    print(subject.translate(key));
}
