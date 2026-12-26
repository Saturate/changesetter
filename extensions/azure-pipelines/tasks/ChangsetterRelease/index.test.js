// Runs the ChangsetterRelease task against real git repos (bare origin + clone)
// with tl and install stubbed, and Azure DevOps played by a local HTTP server.
// The CLI is real (CHANGESETTER_BIN, default target/debug/changesetter; run
// `cargo build` first). Usage: node index.test.js
const Module = require("module");
const http = require("http");
const { execSync } = require("child_process");
const fs = require("fs");
const path = require("path");
const assert = require("assert");

const taskPath = path.join(__dirname, "index.js");

const state = { vars: {}, inputs: {}, out: {}, warnings: [], result: null, calls: [], handler: null, binDir: "", versionPr: true };
// Shaped like System.AccessToken, a JWT, which the CLI sends as a bearer token.
const JOB_TOKEN = "eyJ0eXAiOiJKV1QifQ.eyJzdWIiOiJidWlsZCJ9.c2ln";

const tlStub = {
  getVariable: (k) => state.vars[k],
  setVariable: (k, v) => { state.out[k] = v; },
  warning: (m) => { state.warnings.push(m); console.log(`##[warning]${m}`); },
  getInput: (k) => state.inputs[k],
  getBoolInput: (k) => (k === "versionPr" ? state.versionPr : true),
  prependPath: () => {},
  setResult: (r, m) => { state.result = { r, m }; },
  TaskResult: { Succeeded: 0, Failed: 2 },
};
const origLoad = Module._load;
Module._load = function (request) {
  if (request === "azure-pipelines-task-lib/task") return tlStub;
  if (request.endsWith("shared/install")) return { install: async () => ({ binDir: state.binDir }) };
  return origLoad.apply(this, arguments);
};

// Azure DevOps: records each call and answers with state.handler.
const server = http.createServer((req, res) => {
  let body = "";
  req.on("data", (c) => { body += c; });
  req.on("end", () => {
    const call = { method: req.method, url: `http://${req.headers.host}${req.url}`, body: body ? JSON.parse(body) : null, auth: req.headers.authorization };
    state.calls.push(call);
    let status, data;
    try {
      ({ status, data } = state.handler(call));
    } catch (e) {
      state.handlerError = e;
      ({ status, data } = { status: 500, data: { message: String(e) } });
    }
    const text = typeof data === "string" ? data : JSON.stringify(data);
    res.writeHead(status, { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(text) });
    res.end(text);
  });
});

const task = require(taskPath);

const sh = (cmd, cwd) => execSync(cmd, { cwd, encoding: "utf8", stdio: ["pipe", "pipe", "pipe"] }).trim();
const tmpRoot = fs.mkdtempSync(path.join(require("os").tmpdir(), "changesetter-release-task-"));
const GIT_COMMIT = ["git", "commit"].join(" ");
const REAL_CLI = path.resolve(process.env.CHANGESETTER_BIN || path.join(__dirname, "../../../../target/debug/changesetter"));
if (!fs.existsSync(REAL_CLI)) {
  console.error(`No changesetter binary at ${REAL_CLI}; run cargo build or set CHANGESETTER_BIN`);
  process.exit(1);
}

function initRepo(name) {
  const origin = path.join(tmpRoot, `${name}-origin.git`);
  const work = path.join(tmpRoot, `${name}-work`);
  sh(`git init -q --bare -b main "${origin}"`);
  sh(`git clone -q "${origin}" "${work}" 2>/dev/null`);
  sh(`git config user.name t && git config user.email t@t && git config commit.gpgsign false && git config tag.gpgsign false`, work);
  return { origin, work };
}

// Two commits: the version before the version PR (base), then its merge.
function makeRepo(name, { version, changesets = [], failBump = false, echoHook = false }) {
  const { origin, work } = initRepo(name);
  const manifest = (v) => fs.writeFileSync(path.join(work, "Cargo.toml"), `[package]\nname = "demo"\nversion = "${v}"\n`);
  if (failBump) fs.writeFileSync(path.join(work, "changesetter.toml"), '[hooks]\npost_bump = ["echo bump failed >&2; exit 1"]\n');
  if (echoHook) fs.writeFileSync(path.join(work, "changesetter.toml"), '[hooks]\npost_bump = ["echo hook says hi"]\n');
  manifest("0.9.0");
  sh(`git add -A && ${GIT_COMMIT} -q -m base`, work);
  const base = sh("git rev-parse HEAD", work);
  manifest(version);
  fs.mkdirSync(path.join(work, ".changeset"), { recursive: true });
  fs.writeFileSync(path.join(work, ".changeset/README.md"), "readme\n");
  for (const c of changesets) {
    fs.mkdirSync(path.dirname(path.join(work, `.changeset/${c}.md`)), { recursive: true });
    fs.writeFileSync(path.join(work, `.changeset/${c}.md`), "---\ndemo: minor\n---\n\nLate change\n");
  }
  sh(`git add -A && ${GIT_COMMIT} -q -m "Merged PR 7: Next Release" && git push -q origin main`, work);
  return { origin, work, base, head: sh("git rev-parse HEAD", work) };
}

// npm workspace: apps/web, apps/admin and packages/ui, with packages/* never
// tagged. The merge bumps web and ui.
function makeMonorepo(name) {
  const { origin, work } = initRepo(name);
  const pkg = (dir, n, v) => {
    fs.mkdirSync(path.join(work, dir), { recursive: true });
    fs.writeFileSync(path.join(work, dir, "package.json"), JSON.stringify({ name: n, version: v }));
  };
  fs.writeFileSync(path.join(work, "changesetter.toml"), '[tag]\nskip = ["packages/*"]\n');
  pkg("apps/web", "@s/web", "1.0.0");
  pkg("apps/admin", "@s/admin", "1.0.0");
  pkg("packages/ui", "@s/ui", "0.1.0");
  sh(`git add -A && ${GIT_COMMIT} -q -m base`, work);
  const base = sh("git rev-parse HEAD", work);
  pkg("apps/web", "@s/web", "1.0.1");
  pkg("packages/ui", "@s/ui", "0.1.1");
  sh(`git add -A && ${GIT_COMMIT} -q -m "Merged PR 7: Next Release" && git push -q origin main`, work);
  return { origin, work, base, head: sh("git rev-parse HEAD", work) };
}

const versionPr = (sha, status = "completed", target) => ({
  pullRequestId: 7, status,
  sourceRefName: "refs/heads/changesetter/version-packages",
  lastMergeCommit: { commitId: sha },
  ...(target ? { lastMergeTargetCommit: { commitId: target } } : {}),
});

function handlerFor(head, { merged, prStatus, openPr = null, queryData, target, completed = [] }) {
  return (call) => {
    if (call.url.includes("/pullrequestquery")) {
      assert.deepStrictEqual(call.body.queries, [{ type: "lastMergeCommit", items: [head] }]);
      if (queryData) return { status: 200, data: queryData };
      return { status: 200, data: { queries: call.body.queries, results: [{ [head]: merged ? [versionPr(head, prStatus, target)] : [] }] } };
    }
    if (call.method === "GET" && call.url.includes("searchCriteria.status=active")) {
      return { status: 200, data: { value: openPr ? [openPr] : [] } };
    }
    if (call.method === "GET" && call.url.includes("searchCriteria.status=completed")) {
      return { status: 200, data: { value: completed } };
    }
    if (call.method === "GET" && call.url.includes("/diffs/commits?")) {
      const merge = new URL(call.url).searchParams.get("baseVersion");
      return { status: 200, data: { commonCommit: merge } };
    }
    if (call.method === "POST" && call.url.includes("/pullrequests?")) return { status: 201, data: { pullRequestId: 8 } };
    if (call.method === "POST" && call.url.includes("/labels?")) return { status: 200, data: { name: call.body.name } };
    if (call.method === "PATCH") return { status: 200, data: { pullRequestId: openPr.pullRequestId } };
    throw new Error(`unexpected call ${call.method} ${call.url}`);
  };
}

async function scenario(name, setup, check, binDir = path.dirname(REAL_CLI)) {
  Object.assign(state, { vars: {}, inputs: {}, out: {}, warnings: [], result: null, calls: [], handlerError: null, versionPr: true });
  state.binDir = binDir;
  console.log(`\n=== ${name}`);
  const repo = setup();
  process.chdir(repo.work);
  state.vars = {
    "System.CollectionUri": `http://127.0.0.1:${server.address().port}/org/`,
    "System.TeamProject": "proj",
    "Build.Repository.ID": "repo-id",
    "System.AccessToken": JOB_TOKEN,
    "Build.SourceVersion": repo.head,
    ...repo.vars,
  };
  await task.run();
  if (state.handlerError) throw state.handlerError;
  check(repo);
  console.log(`PASS ${name}`);
}

const remoteTags = (repo) => sh(`git ls-remote --tags "${repo.origin}"`, repo.work);
const remoteBranches = (repo) => sh(`git ls-remote --heads "${repo.origin}"`, repo.work);
const methods = () => state.calls.map((c) => `${c.method} ${new URL(c.url).pathname.split("/").pop()}`);

(async () => {
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  await scenario("commit is the version PR merge: release", () => {
    const r = makeRepo("merge", { version: "1.1.0-rc.0" });
    state.handler = handlerFor(r.head, { merged: true });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "true");
    assert.strictEqual(state.out.version, "1.1.0-rc.0");
    assert.match(remoteTags(r), /refs\/tags\/v1\.1\.0-rc\.0/);
    assert.doesNotMatch(remoteBranches(r), /version-packages/);
    assert.deepStrictEqual(methods(), ["POST pullrequestquery"]);
  });

  await scenario("commit is not a version PR merge: no release, version PR flow", () => {
    const r = makeRepo("plain", { version: "1.1.0", changesets: ["feat-x"] });
    state.handler = handlerFor(r.head, { merged: false });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "false");
    assert.strictEqual(remoteTags(r), "");
    assert.match(remoteBranches(r), /refs\/heads\/changesetter\/version-packages/);
    assert.deepStrictEqual(methods(), ["POST pullrequestquery", "GET pullrequests", "GET pullrequests", "POST pullrequests", "POST labels"]);
    assert.ok(state.calls.every((c) => c.auth === `Bearer ${JOB_TOKEN}`));
    const created = state.calls[3].body;
    assert.match(created.description, /^## demo 1\.1\.0 → 1\.2\.0\n\nLate change$/m);
    assert.ok(created.description.length <= 4000);
    assert.strictEqual(state.out.versionPrId, "8");
  });

  await scenario("changeset in a subdirectory: version PR flow", () => {
    const r = makeRepo("nested", { version: "1.1.0", changesets: ["team/feat-y"] });
    state.handler = handlerFor(r.head, { merged: false });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.match(remoteBranches(r), /refs\/heads\/changesetter\/version-packages/);
  });

  await scenario("not a merge and no changesets: nothing happens", () => {
    const r = makeRepo("idle", { version: "1.1.0" });
    state.handler = handlerFor(r.head, { merged: false });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "false");
    assert.strictEqual(remoteTags(r), "");
    assert.deepStrictEqual(methods(), ["POST pullrequestquery", "GET pullrequests"]);
  });

  await scenario("base input: the version PR targets that branch", () => {
    const r = makeRepo("base-built", { version: "1.1.0", changesets: ["feat-x"] });
    state.handler = handlerFor(r.head, { merged: false });
    state.inputs.base = "release/1.x";
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/release/1.x" } };
  }, () => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    const searches = state.calls.filter((c) => c.method === "GET");
    assert.ok(searches.every((c) => c.url.includes("searchCriteria.targetRefName=refs%2Fheads%2Frelease%2F1.x")), searches.map((c) => c.url).join("\n"));
    const created = state.calls.find((c) => c.method === "POST" && c.url.includes("/pullrequests?"));
    assert.strictEqual(created.body.targetRefName, "refs/heads/release/1.x");
  });

  await scenario("base input written as a full ref: the version PR targets that branch", () => {
    const r = makeRepo("base-full-ref", { version: "1.1.0", changesets: ["feat-x"] });
    state.handler = handlerFor(r.head, { merged: false });
    state.inputs.base = "refs/heads/release/1.x";
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/release/1.x" } };
  }, () => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    const created = state.calls.find((c) => c.method === "POST" && c.url.includes("/pullrequests?"));
    assert.ok(created, "no version PR was created");
    assert.strictEqual(created.body.targetRefName, "refs/heads/release/1.x");
  });

  await scenario("base input: a build of main does nothing", () => {
    const r = makeRepo("base-input", { version: "1.1.0", changesets: ["feat-x"] });
    state.handler = handlerFor(r.head, { merged: false });
    state.inputs.base = "develop";
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.deepStrictEqual(methods(), []);
    assert.doesNotMatch(remoteBranches(r), /version-packages/);
  });

  await scenario("a later push finishes a version PR merge whose run was cancelled", () => {
    const r = makeRepo("recover", { version: "1.3.0" });
    const merge = r.head;
    sh(`${GIT_COMMIT} -q --allow-empty -m unrelated && git push -q origin main`, r.work);
    const head = sh("git rev-parse HEAD", r.work);
    state.handler = handlerFor(head, {
      merged: false,
      completed: [{ ...versionPr(merge, "completed", r.base), targetRefName: "refs/heads/main", closedDate: "2026-02-01T00:00:00Z" }],
    });
    return { ...r, head, merge };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "true");
    assert.strictEqual(state.out.version, "1.3.0");
    const tagged = sh(`git ls-remote "${r.origin}" "refs/tags/v1.3.0^{}"`, r.work);
    assert.ok(tagged.startsWith(r.merge), tagged);
    assert.strictEqual(sh("git rev-parse HEAD", r.work), r.merge, "publish steps must build the tagged commit");
  });

  await scenario("a push after a finished release reports nothing released", () => {
    const r = makeRepo("finished", { version: "1.3.0" });
    const merge = r.head;
    sh(`git tag -a v1.3.0 -m v1.3.0 && git push -q origin v1.3.0`, r.work);
    sh(`${GIT_COMMIT} -q --allow-empty -m unrelated && git push -q origin main`, r.work);
    const head = sh("git rev-parse HEAD", r.work);
    state.handler = handlerFor(head, {
      merged: false,
      completed: [{ ...versionPr(merge, "completed", r.base), targetRefName: "refs/heads/main", closedDate: "2026-02-01T00:00:00Z" }],
    });
    return { ...r, head };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "false");
    assert.strictEqual(state.out.releases, "[]");
    assert.strictEqual(state.out.version, undefined);
    assert.strictEqual(sh("git rev-parse HEAD", r.work), r.head);
  });

  await scenario("no Build.SourceVersion, falls back to git rev-parse HEAD", () => {
    const r = makeRepo("fallback", { version: "2.0.0" });
    state.handler = handlerFor(r.head, { merged: true });
    return { ...r, vars: { "Build.SourceVersion": undefined } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.match(remoteTags(r), /refs\/tags\/v2\.0\.0/);
  });

  await scenario("tag already exists on origin: skipped, still reported", () => {
    const r = makeRepo("existing", { version: "1.1.0" });
    sh(`git tag -a v1.1.0 -m "Release 1.1.0" && git push -q origin v1.1.0 && git tag -d v1.1.0`, r.work);
    state.handler = handlerFor(r.head, { merged: true });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "true");
    assert.strictEqual(state.warnings.length, 0);
    assert.strictEqual(sh("git tag -l v1.1.0", r.work), "", "should not have created a local tag");
  });

  await scenario("tag exists on origin at another commit: version collision, task fails", () => {
    const r = makeRepo("elsewhere", { version: "1.1.0" });
    sh(`git tag -a v1.1.0 -m old ${r.base} && git push -q origin v1.1.0`, r.work);
    state.handler = handlerFor(r.head, { merged: true });
    return { ...r, old: r.base };
  }, (r) => {
    assert.strictEqual(state.result.r, 2);
    console.log(`task failed with: ${state.result.m}`);
    assert.match(state.result.m, /Version collision: tag v1\.1\.0 already exists on origin/);
    assert.notStrictEqual(state.out.released, "true");
    assert.strictEqual(state.out.version, undefined);
    const peeled = sh(`git ls-remote "${r.origin}" "refs/tags/v1.1.0^{}"`, r.work).split(/\s+/)[0];
    assert.strictEqual(peeled, r.old, "existing tag must not move");
  });

  await scenario("active PR whose lastMergeCommit matches (PR validation build): no release", () => {
    const r = makeRepo("active", { version: "1.1.0" });
    state.handler = handlerFor(r.head, { merged: true, prStatus: "active" });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "false");
    assert.strictEqual(state.out.version, undefined);
    assert.strictEqual(remoteTags(r), "");
  });

  await scenario("PR validation build of a version PR merge: nothing tagged or pushed", () => {
    const r = makeRepo("pr-build", { version: "1.1.0", changesets: ["feat-pr"] });
    state.handler = handlerFor(r.head, { merged: true });
    return { ...r, vars: { "Build.Reason": "PullRequest", "Build.SourceBranch": "refs/pull/9/merge" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "false");
    assert.deepStrictEqual(methods(), []);
    assert.strictEqual(remoteTags(r), "");
    assert.doesNotMatch(remoteBranches(r), /version-packages/);
  });

  await scenario("build of a branch other than main: nothing tagged or pushed", () => {
    const r = makeRepo("other-branch", { version: "1.1.0", changesets: ["feat-br"] });
    state.handler = handlerFor(r.head, { merged: true });
    return { ...r, vars: { "Build.Reason": "IndividualCI", "Build.SourceBranch": "refs/heads/feature/x" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "false");
    assert.deepStrictEqual(methods(), []);
    assert.strictEqual(remoteTags(r), "");
    assert.doesNotMatch(remoteBranches(r), /version-packages/);
  });

  await scenario("push build of main: version PR mode runs", () => {
    const r = makeRepo("main-push", { version: "1.1.0" });
    state.handler = handlerFor(r.head, { merged: true });
    return { ...r, vars: { "Build.Reason": "IndividualCI", "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "true");
    assert.match(remoteTags(r), /refs\/tags\/v1\.1\.0/);
  });

  await scenario("query response without results: task fails", () => {
    const r = makeRepo("noresults", { version: "1.1.0" });
    state.handler = handlerFor(r.head, { queryData: { queries: [], count: 0 } });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 2);
    console.log(`task failed with: ${state.result.m}`);
    assert.match(state.result.m, /no results array/);
    assert.strictEqual(remoteTags(r), "");
  });

  await scenario("tags Build.SourceVersion even when HEAD moved", () => {
    const r = makeRepo("pinned", { version: "1.3.0" });
    sh(`${GIT_COMMIT} -q --allow-empty -m later`, r.work);
    state.handler = handlerFor(r.head, { merged: true });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    const peeled = sh(`git ls-remote "${r.origin}" "refs/tags/v1.3.0^{}"`, r.work).split(/\s+/)[0];
    assert.strictEqual(peeled, r.head);
  });

  await scenario("shell syntax in the manifest version reaches git literally", () => {
    const r = makeRepo("inject", { version: "1.0.0-$(touch${IFS}pwned)" });
    state.handler = handlerFor(r.head, { merged: true });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.ok(!fs.existsSync(path.join(r.work, "pwned")), "version was run by a shell");
    assert.match(remoteTags(r), /refs\/tags\/v1\.0\.0-\$\(touch\$\{IFS\}pwned\)/);
  });

  await scenario("changesetter version fails: task fails, no version PR", () => {
    const r = makeRepo("bumpfail", { version: "1.1.0", changesets: ["feat-x"], failBump: true });
    state.handler = handlerFor(r.head, { merged: false });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 2);
    console.log(`task failed with: ${state.result.m.split("\n")[0]}`);
    assert.doesNotMatch(remoteBranches(r), /version-packages/);
    assert.deepStrictEqual(methods(), ["POST pullrequestquery", "GET pullrequests"]);
  });

  await scenario("stale unpushed local tag: replaced and pushed", () => {
    const r = makeRepo("stale", { version: "1.1.0" });
    sh(`${GIT_COMMIT} -q --allow-empty -m next && git tag -a v1.1.0 -m stale && git reset -q --hard HEAD~1`, r.work);
    state.handler = handlerFor(r.head, { merged: true });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    const peeled = sh(`git ls-remote "${r.origin}" "refs/tags/v1.1.0^{}"`, r.work).split(/\s+/)[0];
    assert.strictEqual(peeled, r.head);
  });

  await scenario("API error: task fails, nothing tagged", () => {
    const r = makeRepo("apierr", { version: "1.1.0", changesets: ["feat-x"] });
    state.handler = () => ({ status: 401, data: { message: "TF400813: not authorized" } });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 2);
    console.log(`task failed with: ${state.result.m}`);
    assert.match(state.result.m, /Pull request query failed: HTTP 401/);
    assert.strictEqual(remoteTags(r), "");
    assert.doesNotMatch(remoteBranches(r), /version-packages/);
  });

  await scenario("203 HTML sign-in page: task fails", () => {
    const r = makeRepo("signin", { version: "1.1.0" });
    state.handler = () => ({ status: 203, data: "<html>Sign in</html>" });
    return r;
  }, () => {
    assert.strictEqual(state.result.r, 2);
    console.log(`task failed with: ${state.result.m}`);
  });

  await scenario("merge with leftover changesets: release, then update version PR", () => {
    const r = makeRepo("late", { version: "1.1.0", changesets: ["late-fix"] });
    state.handler = handlerFor(r.head, { merged: true, openPr: { pullRequestId: 9 } });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "true");
    assert.strictEqual(state.out.version, "1.1.0");
    assert.match(remoteTags(r), /refs\/tags\/v1\.1\.0/);
    assert.match(remoteBranches(r), /refs\/heads\/changesetter\/version-packages/);
    assert.deepStrictEqual(methods(), ["POST pullrequestquery", "GET pullrequests", "PATCH 9"]);
  });

  await scenario("monorepo merge: tags each bumped package except [tag] skip", () => {
    const r = makeMonorepo("mono");
    state.handler = handlerFor(r.head, { merged: true, target: r.base });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "true");
    assert.deepStrictEqual(JSON.parse(state.out.releases), [{ name: "@s/web", version: "1.0.1", tag: "@s/web@v1.0.1" }]);
    const tags = remoteTags(r);
    assert.match(tags, /refs\/tags\/@s\/web@v1\.0\.1/);
    assert.doesNotMatch(tags, /@s\/ui|@s\/admin/);
  });

  await scenario("shallow checkout: fetches the merge target from origin", () => {
    const r = makeMonorepo("shallow-src");
    const work = path.join(tmpRoot, "shallow-work");
    sh(`git clone -q --depth=1 "file://${r.origin}" "${work}" 2>/dev/null`);
    sh(`git config user.name t && git config user.email t@t && git config tag.gpgsign false`, work);
    state.handler = handlerFor(r.head, { merged: true, target: r.base });
    return { ...r, work };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.match(remoteTags(r), /refs\/tags\/@s\/web@v1\.0\.1/);
  });

  await scenario("merge that changes no tagged version: no release", () => {
    const r = makeRepo("unchanged", { version: "0.9.0" });
    state.handler = handlerFor(r.head, { merged: true });
    return r;
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "false");
    assert.strictEqual(remoteTags(r), "");
  });

  await scenario("post_bump hook printing to stdout: outputs still set", () => {
    const r = makeRepo("echohook", { version: "1.1.0", changesets: ["late-fix"], echoHook: true });
    state.handler = handlerFor(r.head, { merged: true });
    return r;
  }, () => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "true");
    assert.strictEqual(state.out.versionPrId, "8");
  });

  await scenario("direct release: pushes the commit and its tag", () => {
    const r = makeRepo("direct", { version: "1.1.0", changesets: ["feat-z"] });
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "true");
    assert.match(remoteTags(r), /refs\/tags\/v1\.2\.0/);
    assert.strictEqual(sh("git rev-parse origin/main", r.work), sh("git rev-parse HEAD", r.work));
  });

  await scenario("direct release, tag only on origin: push rejected, origin untouched", () => {
    const r = makeRepo("direct-clash", { version: "1.1.0", changesets: ["feat-z"] });
    sh(`git tag v1.2.0 ${r.base} && git push -q origin v1.2.0 && git tag -d v1.2.0`, r.work);
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 2);
    assert.strictEqual(sh("git ls-remote origin refs/heads/main", r.work).split("\t")[0], r.head);
    assert.strictEqual(remoteTags(r).split("\n").length, 1);
  });

  await scenario("direct release, origin without atomic push: pushes the commit and its tag", () => {
    const r = makeRepo("direct-no-atomic", { version: "1.1.0", changesets: ["feat-z"] });
    sh("git config receive.advertiseAtomic false", r.origin);
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.match(remoteTags(r), /refs\/tags\/v1\.2\.0/);
    assert.strictEqual(sh("git rev-parse origin/main", r.work), sh("git rev-parse HEAD", r.work));
  });

  await scenario("direct release, origin without atomic push, tag only on origin: origin untouched", () => {
    const r = makeRepo("direct-no-atomic-clash", { version: "1.1.0", changesets: ["feat-z"] });
    sh("git config receive.advertiseAtomic false", r.origin);
    sh(`git tag -a v1.2.0 -m old ${r.base} && git push -q origin v1.2.0 && git tag -d v1.2.0`, r.work);
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 2);
    assert.match(state.result.m, /Tag already on origin: refs\/tags\/v1\.2\.0/);
    assert.strictEqual(sh("git ls-remote origin refs/heads/main", r.work).split("\t")[0], r.head);
  });

  await scenario("direct release, origin without atomic push, a tag on origin in the path's way: origin untouched", () => {
    const r = makeRepo("direct-no-atomic-path", { version: "1.1.0", changesets: ["feat-z"] });
    sh("git config receive.advertiseAtomic false", r.origin);
    sh(`git tag v1.2.0/old ${r.base} && git push -q origin v1.2.0/old && git tag -d v1.2.0/old`, r.work);
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 2);
    assert.match(state.result.m, /Tag already on origin: refs\/tags\/v1\.2\.0\/old/);
    assert.strictEqual(sh("git ls-remote origin refs/heads/main", r.work).split("\t")[0], r.head);
  });

  await scenario("direct release, stale local tag a failed push left behind: dropped, release pushed", () => {
    const r = makeRepo("direct-stale", { version: "1.1.0", changesets: ["feat-z"] });
    sh(`git tag v1.2.0 ${r.base}`, r.work);
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "true");
    const peeled = sh(`git ls-remote "${r.origin}" "refs/tags/v1.2.0^{}"`, r.work).split(/\s+/)[0];
    assert.strictEqual(peeled, sh("git rev-parse HEAD", r.work));
  });

  await scenario("direct release fails: task fails with the CLI's error", () => {
    const r = makeRepo("direct-local-clash", { version: "1.1.0", changesets: ["feat-z"] });
    sh("git tag v1.2.0 && git push -q origin v1.2.0", r.work);
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 2);
    assert.match(state.result.m, /Tag already exists: v1\.2\.0/);
    assert.strictEqual(sh("git rev-parse HEAD", r.work), r.head);
  });

  await scenario("direct release, none-only changeset: notes commit pushed, nothing released", () => {
    const r = makeRepo("direct-none", { version: "1.1.0" });
    fs.writeFileSync(path.join(r.work, ".changeset/docs.md"), "---\ndemo: none\n---\n\nDocs tweak\n");
    sh(`git add -A && ${GIT_COMMIT} -q -m none && git push -q origin main`, r.work);
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "false");
    assert.strictEqual(sh("git ls-remote origin refs/heads/main", r.work).split("\t")[0], sh("git rev-parse HEAD", r.work));
    assert.match(sh("git log -1 --format=%s origin/main", r.work), /unreleased/);
  });

  await scenario("direct release, empty changeset: removal commit pushed", () => {
    const r = makeRepo("direct-empty", { version: "1.1.0" });
    fs.writeFileSync(path.join(r.work, ".changeset/refactor.md"), "---\n---\n\nInternal refactor\n");
    sh(`git add -A && ${GIT_COMMIT} -q -m empty && git push -q origin main`, r.work);
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 0, state.result.m);
    assert.strictEqual(state.out.released, "false");
    assert.strictEqual(sh("git ls-remote origin refs/heads/main", r.work).split("\t")[0], sh("git rev-parse HEAD", r.work));
    assert.ok(!fs.existsSync(path.join(r.work, ".changeset/refactor.md")));
  });

  await scenario("direct release, tag fails after the commit: task names git's error", () => {
    const r = makeRepo("direct-lock", { version: "1.1.0", changesets: ["feat-z"] });
    fs.writeFileSync(path.join(r.work, ".git/refs/tags/v1.2.0.lock"), "");
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/heads/main" } };
  }, () => {
    assert.strictEqual(state.result.r, 2);
    assert.match(state.result.m, /changesetter release failed: git tag failed/);
  });

  await scenario("direct release on a PR build: refused before anything is committed", () => {
    const r = makeRepo("direct-pr", { version: "1.1.0", changesets: ["feat-z"] });
    state.versionPr = false;
    state.handler = () => { throw new Error("direct mode calls no API"); };
    return { ...r, vars: { "Build.SourceBranch": "refs/pull/7/merge" } };
  }, (r) => {
    assert.strictEqual(state.result.r, 2);
    assert.match(state.result.m, /only on branch builds/);
    assert.strictEqual(sh("git rev-parse HEAD", r.work), r.head);
  });

  const fakeCli = (name, script) => {
    const dir = path.join(tmpRoot, `fake-${name}`);
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(path.join(dir, "changesetter"), `#!/bin/sh\n${script}\n`, { mode: 0o755 });
    return dir;
  };

  await scenario("CLI older than 0.9.0: task fails naming the version it needs", () => {
    const r = makeRepo("oldcli", { version: "1.1.0" });
    state.handler = handlerFor(r.head, { merged: false });
    return r;
  }, () => {
    assert.strictEqual(state.result.r, 2);
    assert.match(state.result.m, /needs changesetter 0\.9\.0 or newer/);
  }, fakeCli("old", `echo "error: unrecognized subcommand 'version-pr'" >&2; exit 2`));

  await scenario("CLI prints no JSON: task fails instead of crashing", () => {
    const r = makeRepo("nojson", { version: "1.1.0" });
    state.handler = handlerFor(r.head, { merged: false });
    return r;
  }, () => {
    assert.strictEqual(state.result.r, 2);
    assert.match(state.result.m, /printed no JSON/);
  }, fakeCli("nojson", "echo not json"));

  console.log("\nAll scenarios passed");
  server.close();
})().catch((e) => { console.error(e); process.exit(1); });
