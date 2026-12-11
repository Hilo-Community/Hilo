// Fixed Host probe run by Node in the task sandbox. Keep emitted files in memory so
// neither the user's output directory nor Vitest's test discovery can be affected.
const ts = require("typescript");
const path = require("node:path");
const root = process.cwd();
const config = ts.getParsedCommandLineOfConfigFile(
  "tsconfig.json",
  {},
  {
    ...ts.sys,
    onUnRecoverableConfigFileDiagnostic: fail,
  },
);

function fail(...errors) {
  process.stderr.write(
    ts.formatDiagnostics(errors, {
      getCanonicalFileName: (name) => name,
      getCurrentDirectory: () => root,
      getNewLine: () => "\n",
    }),
  );
  process.exitCode = 1;
}

if (config) {
  const options = { ...config.options, noCheck: false };
  const program = ts.createProgram(
    config.fileNames,
    options,
    undefined,
    undefined,
    config.errors,
    config.projectReferences,
  );
  const errors = ts.getPreEmitDiagnostics(program);
  if (errors.length) {
    fail(...errors);
  } else {
    // noEmit projects still need proof that each source compiles. Reuse the
    // checked program and discard the output, including any incremental state.
    options.noEmit = false;
    options.emitDeclarationOnly = false;
    const compiled = new Set();
    const result = program.emit(undefined, (name, _data, _bom, _error, sources) => {
      if (!/\.[cm]?jsx?$/i.test(name)) return;
      for (const source of sources ?? []) {
        if (source.isDeclarationFile || source.checkJsDirective?.enabled === false) continue;
        if (
          /\.[cm]?jsx?$/i.test(source.fileName) &&
          !(source.checkJsDirective?.enabled ?? options.checkJs)
        )
          continue;
        compiled.add(path.relative(root, source.fileName).split(path.sep).join("/"));
      }
    });
    if (result.emitSkipped || result.diagnostics.length) fail(...result.diagnostics);
    else process.stdout.write(JSON.stringify([...compiled]));
  }
}
