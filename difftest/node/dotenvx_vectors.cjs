// Generates crates/data-proxy/tests/vectors/dotenvx.json from the real dotenvx Parse class.
// Run from the repo root: bun difftest/node/dotenvx_vectors.cjs
const path = require("node:path");
const fs = require("node:fs");
const base = path.resolve(
	"node_modules/.bun/@dotenvx+dotenvx@1.75.1/node_modules/@dotenvx/dotenvx/src/lib/helpers",
);
const Parse = require(path.join(base, "parse.js"));

const PRIVATE_KEY =
	"74e2fdee6560cce4acc0317a7755fd83a16650e9a6ba6dc1bf8289b9202e094d";
const cases = [
	{
		src: "A=1\nB=hello world # comment\nC=\"quoted # not comment\"\nD='single $A'\nE=`back $A`\n",
	},
	{
		src: "A=x\nB=${A}\nC=$A-suffix\nD=${UNSET:-def}\nE=${A:-def}\nF=${UNSET-def}\nG=${A:+alt}\nH=${UNSET:+alt}\nI=\\$A\nJ=\"${A}\\n${B}\"\nK='${A}'\nL=${K}\nM=${A}${B}$C\n",
	},
	{
		src: 'export X=1\nY: two\n  Z  =  spaced value  \nEMPTY=\nEMPTYQ=""\nDOT.KEY=d\nDASH-KEY=e\n',
	},
	{ src: "M=\"line1\nline2\"\nN='a\nb'\nO=\"tab\\tnl\\ncr\\r\"\nP='raw\\n'\n" },
	{ src: "W=1\r\nX=2\rY=3\r\n" },
	{ src: "DUP=1\nDUP=2\nREF=$DUP\n" },
	{
		src: "A=file\nB=$A\nC=${HOME_X}\n",
		processEnv: { A: "env", HOME_X: "/home/x" },
	},
	{ src: "A=file\nB=$A\n", processEnv: { A: "env" }, overload: false },
	{ src: "SELF=${SELF}\nLOOP=$LOOP2\nLOOP2=$LOOP\n" },
	{
		src: 'Q1="unterminated\nQ2=after\n# comment line\n   # indented comment\nINLINE=val#nospace\nHASH="a#b" # c\n',
	},
	{ src: 'J={"a":1}\nU=${A:-${B}}\nV=pre${UNSET}post\nESC="\\"quoted\\""\n' },
	{ src: "LIT='$X'\nX=1\nUSE=$LIT\n" },
	{ src: "MIX=`a \"b\" 'c'`\nSPACE_BEFORE= value\nTAB=\tval\t\n" },
	{
		src: 'HELLO="encrypted:BEfQCyUXXCMzr2Gal0R4HqPdoRj38W7hnaMxFLfTmPZft9IWbGL3tDjogjQbndccliORQ3HE/xudffv8E57YErEKz+ONTA8tHPtqPuNCSIX/EfBvYj9u4c2t3NACsLNumNeI/ZRl"\nREF=$HELLO\n',
		privateKey: PRIVATE_KEY,
	},
	{
		src: 'MULTI="encrypted:BLwIeBFS0UKcjesqXEbkjBBem10YWp3QNBIhT4uGIbpn5+HZrp/wMXZo8QArzPkZZMXzHKUgYHUKjqyBaLSiS8VlGdsYL1U2quZx+yGYd0veis2reC0yEzjtT8pa/RQyKiAqHg=="\n',
		privateKey: PRIVATE_KEY,
	},
	{
		src: "SECRET=encrypted:BMFlrbeGWUneltpLmwRa/RufQisR5p6FXDIs3h8uN85a9+NDEHxpjQTuDtws/906UfR4lh1TojZXoc3KJH2df3/zuDezFpqPeP0ragig3Pm6ww8Q8sQu8ssLeVtOx5nIt9Y/t9IksgcO3EBlPg==\n",
		privateKey: PRIVATE_KEY,
	},
	{
		src: "SECRET=encrypted:BMFlrbeGWUneltpLmwRa/RufQisR5p6FXDIs3h8uN85a9+NDEHxpjQTuDtws/906UfR4lh1TojZXoc3KJH2df3/zuDezFpqPeP0ragig3Pm6ww8Q8sQu8ssLeVtOx5nIt9Y/t9IksgcO3EBlPg==\n",
		privateKey:
			"74e2fdee6560cce4acc0317a7755fd83a16650e9a6ba6dc1bf8289b9202e094e",
	},
	{ src: "SECRET=encrypted:BMFlrbeGWUneltpLmwRa\n", privateKey: PRIVATE_KEY },
	{ src: "SECRET=encrypted:abc\n" },
	{ src: "SECRET=encrypted:abc\n", privateKey: "zz" },
	{
		src: "SECRET=encrypted:BMFlrbeGWUneltpLmwRa/RufQisR5p6FXDIs3h8uN85a9+NDEHxpjQTuDtws/906UfR4lh1TojZXoc3KJH2df3/zuDezFpqPeP0ragig3Pm6ww8Q8sQu8ssLeVtOx5nIt9Y/t9IksgcO3EBlPg==\n",
		privateKey: `74e2fdee6560cce4acc0317a7755fd83a16650e9a6ba6dc1bf8289b9202e094e,${PRIVATE_KEY}`,
	},
];

const out = cases.map((c) => {
	const processEnv = { ...(c.processEnv || {}) };
	const overload = c.overload ?? true;
	const r = new Parse(
		c.src,
		c.privateKey || null,
		processEnv,
		overload,
		"DOTENV_PRIVATE_KEY",
	).run();
	return {
		src: c.src,
		processEnv: c.processEnv || {},
		overload,
		privateKey: c.privateKey || null,
		parsed: r.parsed,
		injected: Object.keys(r.injected),
		preExisted: Object.keys(r.preExisted),
		errors: r.errors.map((e) => e.messageWithHelp),
	};
});
fs.writeFileSync(
	"crates/data-proxy/tests/vectors/dotenvx.json",
	`${JSON.stringify(out, null, 2)}\n`,
);
console.log(`wrote ${out.length} cases`);
