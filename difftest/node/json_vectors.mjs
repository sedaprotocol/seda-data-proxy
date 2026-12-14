// Generates ground-truth vectors for the Rust JSON implementation:
// V8's JSON.parse error messages and JSON.stringify(JSON.parse(x)) output.
import { writeFileSync } from "node:fs";

const invalid = [
	"", " ", "plain text body", "{", "}", "[", "]", "{\"a\"", "{\"a\":", "{\"a\":1", "{\"a\":1,", "{\"a\":1,}",
	"[1,]", "[1 2]", "{\"a\" 1}", "{a:1}", "{'a':1}", "nul", "tru", "fals", "undefined", "NaN", "Infinity",
	"[object Object]", "01", "-", "-a", "1.", "1.e5", "1e", "1e+", ".5", "+1", "0x10", "\"abc", "\"a\nb\"",
	"\"\\x\"", "\"\\u12\"", "\"\\u12G4\"", "123 456", "{} x", "[] []", "\"a\" \"b\"", "{\"a\":1}}", "[1]]",
	"\t\n\r {\"a\": nope}", "{\"a\":1,\"b\":[1,2,{\"c\":true,\"d\":nulx}]}",
	"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "{\"key\":\"value\",\"other\":\"thing\", oops}",
	"{\"key\":\"value\",\"other\":\"thing\",\"third\":\"x\" oops}",
	"<html><body>Bad Gateway</body></html>", "Internal Server Error", "{\n\"a\":\n1,\n\"b\": x\n}",
	"[\n1,\n2,\n]", "\u00e9", "\"\u0001\"", "{\"a\":\"b\"\u00a0}", "😀", "{\"emoji\":\"😀\" x}",
	"1 2 3 4 5 6 7 8 9 10 11 12 13 14 15", "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,x]", "{\"a\":01}",
	"[-]", "[1e]", "[1.]", "{\"a\":\"\\uD800\"} z", "\"\\", "[\"a\",]", "{,}", "{\"a\",}", "[,1]",
	"{\"a\":1 \"b\":2}", "{\"a\"::1}", "{\"a\":1}\u0000", "\u00a0{}", "\ufeff{}", "{\"a\":tru}", "{\"a\":t}",
	"[true false]", "{\"\":1,\"x\":}", "-0.", "-01", "1E", "2e-", "[01]", "123abc", "12345678901234567890x",
	"[1", "[1,", "{\"a\":1,\"b\"", "\"", "\"\\u12", "\"\\u", "{\n\"a\" 1}", "{\r\n\"a\" 1}", "[\n\n1 2]",
	"{\r\"a\" 1}", "[\u2028 1 2]", "[1,\n 2\n 3]", "\"a\u2028\" 1", "[\"\\u0041\" 1]", "[1e5 x]",
	"{\"a\":1}\n\n x", "[nulll]", "[truex]", "{\"a\" : tru", "  ", "\n", "{\"a\":[1,2,3,4,5,6,7,8,9,0]} trailing",
	"[\"aaaaaaaaaaaaaaaaaaaa\", x, \"bbbbbbbbbbbbbbbbbbbbbbbbbbbb\"]", "[\"\\uD83D\\uDE00\", x]",
	"0123", "[-0x1]", "{\"a\":-}", "{\"a\":1.5.5}", "1.5e5.5", "[1.5e]", "\"\\ud800\\u\"", "x".repeat(21),
	"x".repeat(20), "{\"abcdefghij\":x}", "y".repeat(9) + "😀" + "zzzzzzzzzz" + "q",
];

const valid = [
	"{}", "[]", "null", "true", "false", "0", "-0", "1.0", "1e21", "1e-7", "1E+21", "123456789.123456789",
	"12345678901234567890", "5e-324", "1.7976931348623157e308", "2e308", "-2e308", "0.1", "0.30000000000000004",
	"100", "1e2", "1.5e-10", "123e-20", "4.35", "0.000001", "0.0000001", "1234567890123456789012", "9007199254740993",
	"{\"b\":1,\"2\":\"two\",\"1\":\"one\",\"a\":{\"10\":1,\"9\":2,\"x\":3},\"4294967295\":5,\"4294967294\":6,\"01\":7,\"-1\":8,\"1.5\":9,\"0\":10}",
	"{\"a\":1,\"b\":2,\"a\":3}", "{\"1\":1,\"1\":2}", "{\"__proto__\":1,\"constructor\":2}",
	"\"line\\nbreak\\u0001\\u2028\\u001f\\u007f\\u0080\\b\\f\\t\\r\\\\\\/\\\"\"",
	"\"\\uD83D\\uDE00\"", "\"\\uD800\"", "\"\\uDC00x\"", "\"\\uDBFF\\uDFFF\"", "\"😀é\"",
	" \t\n\r[1, 2 ,3] ", "[[[[[]]]]]", "{\"a\":{\"b\":{\"c\":[1,{\"d\":null}]}}}", "\"\"",
	"[1.10, 2.200, 3e0, -4.5E-1]", "{\"\":\"\",\" \":\" \"}", "[1e400]", "[-1e-400]", "0.1e1", "1e+0",
	"[255, 256, 65535, 4294967296, 1e15, 1e16, 1e17, 123456789012345680000]",
	"{\"9\":1,\"10\":2,\"8\":3,\"x\":0,\"0\":4}",
];

const out = { invalid: [], valid: [], numbers: [] };
for (const src of invalid) {
	try {
		JSON.parse(src);
		out.invalid.push({ src, ok: true });
	} catch (error) {
		out.invalid.push({ src, message: String(error) });
	}
}
for (const src of valid) {
	out.valid.push({ src, out: JSON.stringify(JSON.parse(src)), pretty: JSON.stringify(JSON.parse(src), null, 2) });
}
const numberSamples = [
	0, -0, 1, -1, 0.1, 0.5, 1 / 3, 2 / 3, 1e21, 1e-7, 1e-6, 123e-20, 5e-324, 1.7976931348623157e308,
	9007199254740993, 1234567890123456789012, 100, 1e100, 4.35, 0.000001, 0.0000001, 123456789.123456789,
	-1.25e3, 2 ** 53, 2 ** 64, 1e20, 1e22, 0.1 + 0.2, 1.005, 25.3519, 1.5e-10,
];
for (const n of numberSamples) {
	out.numbers.push({ bits: Buffer.from(new Float64Array([n]).buffer).toString("hex"), out: String(n) });
}
writeFileSync(process.argv[2], JSON.stringify(out, null, 1));
