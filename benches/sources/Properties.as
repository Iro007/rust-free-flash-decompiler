package fixture {
    public final class Properties {
        private var reads:int = 0;
        private var writes:int = 0;
        private var current:int = 10;

        public function get value():int {
            ++reads;
            return current;
        }

        public function set value(next:int):void {
            ++writes;
            current = next;
        }

        public function update(step:int):String {
            var old:int = value++;
            value += step;
            var last:int = --value;
            return [old, last, current, reads, writes].join(":");
        }

        public function indexed(items:Array, i:int):String {
            var before:* = items[i++]++;
            items[i] *= 2;
            var after:* = ++items[i];
            return [before, after, i, items.join(",")].join(";");
        }

        public function key(obj:Object, name:String):String {
            var was:Boolean = name in obj;
            var x:* = obj[name];
            obj[name] = x == null ? 1 : x + 1;
            var result:String = name + ":" + obj[name];
            var removed:Boolean = delete obj[name];
            return [was, result, removed, name in obj].join(";");
        }
    }
}
