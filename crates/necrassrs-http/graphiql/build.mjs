// Builds src/graphiql.html: one self-contained page with every script, style,
// font, and worker inlined. Run `pnpm install --frozen-lockfile && pnpm build`.
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import * as esbuild from 'esbuild';

const here = (path) => fileURLToPath(new URL(path, import.meta.url));
// Resolve worker entry points from @graphiql/react so they use the same monaco
// packages as the editor itself.
const require = createRequire(import.meta.resolve('@graphiql/react'));
const common = { bundle: true, minify: true, write: false, legalComments: 'none', logLevel: 'warning' };

function single(result, extension) {
  const files = result.outputFiles.filter((file) => file.path.endsWith(extension));
  if (files.length !== 1) throw new Error(`expected one ${extension} output, got ${files.length}`);
  return files[0].text;
}

const workerPlugin = {
  name: 'necrassrs-worker',
  setup(build) {
    build.onResolve({ filter: /^necrassrs-worker:/ }, (args) => ({
      path: require.resolve(args.path.slice('necrassrs-worker:'.length)),
      namespace: 'necrassrs-worker',
    }));
    build.onLoad({ filter: /.*/, namespace: 'necrassrs-worker' }, async (args) => {
      const result = await esbuild.build({ ...common, entryPoints: [args.path], format: 'iife', outfile: 'worker.js' });
      return { contents: `export default ${JSON.stringify(single(result, '.js'))};`, loader: 'js' };
    });
  },
};

const app = await esbuild.build({
  ...common,
  entryPoints: [here('entry.js')],
  format: 'esm',
  outdir: 'out',
  loader: { '.ttf': 'dataurl' },
  plugins: [workerPlugin],
});
const rawScript = single(app, '.js');
const style = single(app, '.css');

// Inside <script>, the HTML tokenizer treats `<!--` followed by `<script` as an
// escaped region in which the real closing tag would be ignored. esbuild already
// writes `</script` as `<\/script`; rewrite the remaining `<` as `\x3C`, which
// means the same character in string, template, and regular-expression literals.
// Positions after a backslash or in `(?<` group syntax are left alone and then
// rejected by the check below.
const script = rawScript.replace(/(?<!\\|\(\?)<(?=!--|script)/gi, '\\x3C');
// The rewritten bundle must still parse, and reprinting both versions must agree
// once the escape is mapped back. A `<` outside a literal would not parse after
// the rewrite, so this rejects any change to the program's tokens.
const reprint = async (code) =>
  (await esbuild.transform(code, { minify: true, format: 'esm' })).code.replaceAll('\\x3C', '<');
if ((await reprint(script)) !== (await reprint(rawScript))) {
  throw new Error('escaping HTML-sensitive sequences changed the bundled program');
}
for (const [name, text, forbidden] of [
  ['script', script, /<!--|<\/?script/i],
  ['style', style, /<\/style/i],
]) {
  if (forbidden.test(text)) throw new Error(`${name} contains a sequence that would end its element early`);
}

const hash = createHash('sha256').update(script).digest('base64');
const csp = [
  "default-src 'none'",
  `script-src 'sha256-${hash}'`,
  'worker-src blob:',
  "style-src 'unsafe-inline'",
  'font-src data:',
  'img-src data:',
  'connect-src *',
  "base-uri 'none'",
  "form-action 'none'",
].join('; ');

const parts = readFileSync(here('template.html'), 'utf8').split(/(__CSP__|__STYLE__|__SCRIPT__)/);
const values = { __CSP__: csp, __STYLE__: style, __SCRIPT__: script };
const html = parts.map((part) => values[part] ?? part).join('');
writeFileSync(here('../src/graphiql.html'), html);
console.log(`wrote src/graphiql.html (${html.length} bytes, script sha256-${hash})`);
