import fixture.Properties;
var props:Properties = new Properties();
for each (var step:int in [5, -5, 0, 2147483647, -2147483648]) {
    print(props.update(step));
}
for (var i:int = 0; i < 4; i++) {
    print(props.indexed([1, 5, -3, "6", 1.75], i));
}
var record:Object = {label: "value", age: 3, "a.b": false};
for each (var key:String in ["label", "age", "missing", "a.b", "age"]) {
    print(props.key(record, key));
}
