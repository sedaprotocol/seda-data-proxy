// Generates ground-truth vectors for the Rust jsonpath-plus port:
// `JSONPath({ path, json })` results (or thrown error messages).
// jsonpath-plus only resolves from workspace/data-proxy, so run a copy from
// there: `cp difftest/node/jsonpath_vectors.mjs workspace/data-proxy/tmp.mjs
// && (cd workspace/data-proxy && bun tmp.mjs; rm tmp.mjs)`.
import { writeFileSync } from "node:fs";
import { JSONPath } from "jsonpath-plus";

const docs = [
	{
		data: {
			price: 42.5,
			items: [
				{ id: 1, v: "x" },
				{ id: 2, v: "y" },
				{ id: 3, v: "z" },
			],
			name: "Tatooine",
			flag: true,
			none: null,
		},
		list: [10, 20, 30, 40, 50],
	},
	{
		"a.b": { "~c": 1, "*": 2, "": 3, "1": 4 },
		arr: [[1, 2], [3, [4, 5]], { k: [6] }, null, "str", 0, false, ""],
		"$": "dollar",
		nested: { deep: { deeper: { value: "found", list: [{ p: 1.5 }, { p: -2 }] } } },
		prices: { BTC: { usd: 100000, eur: 90000 }, ETH: { usd: 3000 } },
		unicode: "héllo 😀",
		spaces: { "with space": "ok", "quote'key": "q" },
	},
];

const paths = [
	"$", "$.*", "$..*", "$..", "$.[", "$.data", "$.data.price", "$.data.items[*].id", "$.data.items[0]", "$.data.items[-1:]",
	"$.data.items[1:]", "$.data.items[:2]", "$.data.items[0:0]", "$.list[2:0]", "$.list[-2]", "$.list[-10:2]", "$.list[1:100:2]",
	"$.list[?(@ >= 30)]", "$.list[?(@ == '20')]", "$.list[?(@ === '20')]", "$.list[(@.length - 2)]", "$.list[(1)]",
	"$.data.items[?(@.id % 2)].v", "$.data.items[?(!(@.id > 1))]", "$.data.items[?(@.v > 'x')].id", "$.data.items[?(@.v in @)]",
	"$.data.items[?(@.id >= 2 && @.v != 'z')]", "$.data.items[?(@.id == 2 ? true : false)]", "$..items[?(@.v.toUpperCase() === 'Z')]",
	"$..[?(@.id)]", "$..v", "$..price", "$.data..id", "$.data.items.length", "$.data.items[?(@.v.length == 1)].id",
	"$.data.items[?(@property == 1)]", "$.data.items[?(@parentProperty == 'items')].id", "$.data.items[?(@parent.length === 3)].id",
	"$.data.items[?(@root.list[0] === 10)].id", "$.data.items[?(typeof @.id === 'number')].id", "$.data.items[?(void 0)]",
	"$.data.items[?(@.id === undefined)]", "$.data.items[?(@.missing === undefined)].id", "$.data.items[?(@.v.includes('y'))].id",
	"$.data.items[?(@.v.indexOf('z') === 0)].id", "$.data.items[?(['x','z'].includes(@.v))].id", "$.data.items[?(@.v.match(/Z/i))].id",
	"$.data.items[?(@.v.split('').length === 1)].id", "$.data.items[?(@.id.toFixed(2) === '2.00')].id", "$.data.items[?(@.id + '' === '3')].id",
	"$.data.items[?(x = 2, @.id === x)].id", "$.data.items[?(@.id - 1)].id", "$.data.items[?(@.id * 2 > 3)].id", "$.data.items[?(@.id / 2 === 1)].id",
	"$.data.items[?(-@.id < -2)].id", "$.data.items[?(+@.v)]", "$.data.items[?(~@.id === -2)].id", "$.data.items[?(@.id << 1 === 4)].id",
	"$.data.items[?(@.id | 0)].id", "$.data.items[?(@.id & 1)].id", "$.data.items[?(@.id ^ 1)].id", "$.data.items[?(@.id >> 1)].id",
	"$.data.items[?(@.id >>> 0 === 3)].id", "$.data.items[?(@.id || 0)].id", "$.data.items[?(@.nope && @.nope.x)]",
	"$.data.*@string()", "$.data.*@boolean()", "$.data.*@null()", "$.data.*@scalar()", "$.data.*@object()", "$.data.*@array()",
	"$..*@integer()", "$..*@nonFinite()", "$.data.name~", "$.data.items[1]~", "$.data.items[*]~", "$.data.items[0].^", "$.data.items[0]^^",
	"$..id^", "$.data.items[?(@.id==2)]^", "$.data[price,name]", "$.data['price','name']", "$['data']['items'][0]['v']", "$[\"data\"].name",
	"$.data.`name", "$.data.name.length", "$.data.name[2]", "$.data.name[1:3]", "$.data.flag.length", "$.data.none.x", "$.data.price.toFixed",
	"data.price", "price", "..price", "$.data.items[?(@.id>1)][?(@.v)]", "$..items[?(@.id)][v]",
	"$['a.b']", "$['a.b']['~c']", "$['a.b']['*']", "$['a.b'].*", "$['a.b']['1']", "$['a.b'][1]", "$['a.b']['']", "$.$", "$['$']",
	"$.arr[*][*]", "$.arr[0][1]", "$.arr..*", "$.arr[?(@ === null)]", "$.arr[?(@ == 0)]", "$.arr[?(!@)]", "$.arr[?(@ && @.length)]",
	"$.arr[?(@.k)]", "$.arr[?(@.k[0] === 6)]", "$..[?(@ === 5)]", "$..[?(@.p < 0)].p", "$.nested..value", "$.nested.deep.deeper.list[*].p",
	"$.prices.*.usd", "$.prices[*][?(@ > 50000)]", "$.prices..usd", "$.prices.*~", "$.prices[?(@.eur)]~", "$.unicode.length", "$.unicode[7]",
	"$.unicode[?(@)]", "$.spaces['with space']", "$.spaces[*]", "$..[?(@property === 'usd')]", "$..[?(@path === \"$['prices']['ETH']\")]",
	"$.data.items[?(@.v.startsWith(/x/))]", "$.data.items[?(@.v.repeat(-1))]", "$.data.items[?(@.x.y)]", "$.data.items[?(nope)]",
	"$.data.items[?(@.constructor)]", "$.data.items[?(@.__proto__)]", "$.data.items[?(@.v.constructor)]", "$.data.items[?(@.id())]",
	"$.data.items[?(@[@.v])]", "$.data.items[?(@['id'] === 1)].v", "$.data.items[?(@.id ** 2)]", "$.data.items[?(@.id ?? 1)]",
	"$.data.items[?(this)]", "$.data.items[?(@.id++)]", "$.data.items[?((1, 2))]", "$.data.items[?(@.a = 1)]", "$.data.items[?([1,,2])]",
	"$.data.items[?(@.)]", "$.data.items[?(1 +)]", "$.data.items[?('abc)]", "$.data.items[?(@ ==)]", "$.data.items[?(@.v.)]",
	"$.data.items[(@.length)]", "$.data.items[(-1)]", "$.data.items[(null)]", "$.data.items[(undefined)]", "$.data.items[(true)]",
	"$.data.items[('0')]", "$.data.items[('*')].id", "$.data.items[('1:')].id", "$.data.@foo()", "$.data.@other()", "$~", "$.data~",
	"constructor", "toString", "$.constructor", "$..constructor", "", "$.", "$..[0]", "$[0]", "$.list[0][0]", "$.list.*.length",
];

const out = [];
docs.forEach((json, doc) => {
	for (const path of paths) {
		try {
			const result = JSONPath({ path, json });
			out.push({ doc, path, result: result === undefined ? { undefined: true } : result });
		} catch (e) {
			out.push({ doc, path, error: `${e}` });
		}
	}
});

writeFileSync(
	new URL("../../crates/data-proxy/tests/vectors/jsonpath.json", import.meta.url),
	JSON.stringify({ docs, cases: out }, null, "\t"),
);
console.log(`wrote ${out.length} cases`);
