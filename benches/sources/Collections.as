package fixture {
    public class Collections {
        public function totals(items:Array):Array {
            var out:Array = [];
            var running:Number = 0;
            for (var i:int = 0; i < items.length; i++) {
                var value:Number = Number(items[i]);
                if (isNaN(value)) continue;
                running += value;
                out.push(running);
            }
            return out;
        }

        public function labels(items:Array, prefix:String):String {
            return items.map(function (item:*, i:int, all:Array):String {
                return prefix + i + ":" + item + "/" + all.length;
            }).join(",");
        }

        public function counter(n:int):Function {
            var count:int = n;
            return function (step:int = 1):int {
                count += step;
                return count;
            };
        }

        public function locate(text:String):String {
            var pattern:RegExp = /([a-z]+)([0-9]+)/gi;
            return text.replace(pattern, "$2-$1");
        }

        public function describe(items:Array):String {
            var out:Array = [];
            for each (var v:* in items) {
                if (v is Array) {
                    out.push((v as Array).length);
                } else {
                    out.push(typeof v);
                }
            }
            return out.join(",");
        }
    }
}
