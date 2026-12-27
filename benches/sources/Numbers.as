package fixture {
    public class Numbers {
        public function rotate(x:uint, n:uint):uint {
            return (x << n) | (x >>> (32 - n));
        }

        public function bounds(x:Number, y:Number):String {
            return [x % y, x / y, x < y, x >= y, x != x, int(x), uint(y)].join(":");
        }

        public function compare(x:*, y:*):String {
            return [x == y, x === y, x !== y, x + y, x || y, x && y].join(";");
        }

        public function math(x:Number):Number {
            return Math.round(Math.sqrt(Math.abs(x)) * 100) / 100;
        }

        public function constants():String {
            var x:Number = 0 / 0;
            var y:Number = 1 / -0.0;
            return [x == x, x <= 0, x > 0, y, y + Infinity, 0x80000000 >>> 2].join(",");
        }
    }
}
