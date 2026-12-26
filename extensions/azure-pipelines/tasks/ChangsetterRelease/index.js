const tl = require("azure-pipelines-task-lib/task");
const { execSync, execFile, spawnSync } = require("child_process");
const path = require("path");
// prepare.js copies shared/ into each task, since Azure Pipelines ships every
// task folder on its own.
const { install } = require("./shared/install");

function exec(cmd) {
  return execSync(cmd, { encoding: "utf8", stdio: ["pipe", "pipe", "pipe"] });
}

// What git says, before sending anything, when the remote doesn't advertise
// atomic pushes, as Azure Repos doesn't. LC_ALL=C keeps it in English.
const NO_ATOMIC_PUSH = "does not support --atomic push";

function git(args) {
  // No shell: a tag name can hold `$` or backticks, which git allows.
  return spawnSync("git", args, { encoding: "utf8", env: { ...process.env, LC_ALL: "C" } });
}

function check(run, what) {
  if (run.error) throw run.error;
  if (run.status !== 0) throw new Error(`${what} failed: ${(run.stderr || "").trim()}`);
  if (run.stdout) process.stdout.write(run.stdout);
  if (run.stderr) process.stderr.write(run.stderr);
}

// git stores tags as paths, so origin's `ui` blocks a new `ui/v1.0.1`, and
// the other way round.
function blocks(existing, wanted) {
  return existing === wanted || wanted.startsWith(`${existing}/`) || existing.startsWith(`${wanted}/`);
}

// One atomic push, so a rejected branch never leaves its tags behind
// pointing at a commit on no branch. Where the remote has no atomic push:
// stop if origin already has one of the tags, then the branch, and the tags
// only once it landed.
function pushRelease(branchRef, refs) {
  const atomic = git(["push", "--atomic", "origin", branchRef, ...refs]);
  if (atomic.status === 0 || !(atomic.stderr || "").includes(NO_ATOMIC_PUSH)) {
    check(atomic, "git push");
    return;
  }
  console.log("origin doesn't support atomic pushes; pushing the branch, then the tags");
  if (refs.length > 0) {
    const listed = git(["ls-remote", "--tags", "--refs", "origin"]);
    check(listed, "git ls-remote");
    const names = listed.stdout.split("\n").map((l) => l.split("\t")[1]).filter(Boolean);
    const taken = names.filter((n) => refs.some((r) => blocks(n, r)));
    if (taken.length > 0) throw new Error(`Tag already on origin: ${taken.join(", ")}`);
  }
  check(git(["push", "origin", branchRef]), "git push");
  if (refs.length === 0) return;
  try {
    check(git(["push", "origin", ...refs]), "git push");
  } catch (e) {
    throw new Error(`${e.message}\nThe release commit is on origin without its tags. Once the cause is fixed, run \`changesetter tag --since HEAD^ --push\` on that commit to push them.`);
  }
}

// A self-hosted agent keeps its clone, and with it the tags of a run whose
// push was rejected. `release` refuses a tag that exists locally, so such a
// tag would block every later release. Only names are asked for: fetching
// origin's tags would download every tagged commit into a shallow clone.
function dropLocalOnlyTags() {
  const remote = git(["ls-remote", "--tags", "--refs", "origin"]);
  check(remote, "git ls-remote");
  const onOrigin = new Set(remote.stdout.split("\n").map((l) => l.split("\t")[1]).filter(Boolean));
  const local = git(["for-each-ref", "--format=%(refname)", "refs/tags"]);
  check(local, "git for-each-ref");
  for (const ref of local.stdout.split("\n").filter(Boolean)) {
    if (onOrigin.has(ref)) continue;
    console.log(`Dropping local tag ${ref.slice("refs/tags/".length)}, which origin doesn't have`);
    check(git(["update-ref", "-d", ref]), "git update-ref");
  }
}

async function directRelease(binDir) {
  const bin = path.join(binDir, "changesetter");
  // Checked before `release` commits anything: on a PR or tag build there is
  // no branch to push the release to.
  const branch = tl.getVariable("Build.SourceBranch") || "";
  if (!branch.startsWith("refs/heads/")) {
    throw new Error(`Direct release runs only on branch builds; Build.SourceBranch is "${branch}"`);
  }

  exec(`git config user.name "Azure Pipelines"`);
  exec(`git config user.email "azuredevops@users.noreply.dev.azure.com"`);
  dropLocalOnlyTags();

  // "Nothing to release" exits 0, so a failure here is real (an existing
  // tag, a dirty tree, a bad changeset, a failing hook) and fails the task.
  // Its stderr reaches the log either way: progress, and warnings such as
  // versions the last commit left untagged.
  const before = exec("git rev-parse HEAD").trim();
  const run = spawnSync(bin, ["release", "--output", "json"], { encoding: "utf8", maxBuffer: 16 * 1024 * 1024 });
  if (run.stderr) process.stderr.write(run.stderr);
  if (run.error) throw run.error;
  if (run.status !== 0) {
    // Progress and post_bump hook output come before the CLI's own error,
    // which is the last `error: ` line.
    const lines = (run.stderr || "").trim().split("\n");
    const reason = ([...lines].reverse().find((l) => l.startsWith("error: ")) || `exit code ${run.status}`).replace(/^error: /, "");
    throw new Error(`changesetter release failed: ${reason}`);
  }
  const output = run.stdout;

  let parsed;
  try {
    parsed = JSON.parse(output);
  } catch {
    console.log("No JSON output from release (nothing to release)");
    tl.setVariable("released", "false");
    tl.setVariable("releases", "[]");
    return;
  }

  const releases = parsed.releases || [];
  // Push whatever release committed: also notes from `none`-only changesets,
  // or removed empty changesets, which release nothing.
  const committed = exec("git rev-parse HEAD").trim() !== before;
  if (!committed) {
    tl.setVariable("released", "false");
    tl.setVariable("releases", "[]");
    return;
  }

  // The tags are named because --follow-tags silently skips one the remote
  // already has, and every lightweight tag; named, such a tag rejects the
  // push. The checkout is a detached HEAD, so the branch is named too.
  const refs = releases.filter((r) => r.tag).map((r) => `refs/tags/${r.tag}`);
  pushRelease(`HEAD:${branch}`, refs);

  if (releases.length === 0) {
    tl.setVariable("released", "false");
    tl.setVariable("releases", "[]");
    return;
  }
  tl.setVariable("released", "true");
  tl.setVariable("releases", JSON.stringify(releases));
  tl.setVariable("version", releases[0].version);
  console.log(`Released: ${releases.map((r) => `${r.name}@${r.version}`).join(", ")}`);
}

// The CLI does the whole version-PR loop: it finds the version PR this
// commit merged, tags what it released, and creates or updates the next
// version PR. The task only maps pipeline variables to the environment the
// CLI reads and turns its JSON into output variables.
function runVersionPr(bin, prTitle) {
  const env = {
    ...process.env,
    SYSTEM_ACCESSTOKEN: tl.getVariable("System.AccessToken") || "",
    SYSTEM_COLLECTIONURI: tl.getVariable("System.CollectionUri") || "",
    SYSTEM_TEAMPROJECT: tl.getVariable("System.TeamProject") || "",
    BUILD_REPOSITORY_ID: tl.getVariable("Build.Repository.ID") || "",
    BUILD_REPOSITORY_NAME: tl.getVariable("Build.Repository.Name") || "",
    BUILD_SOURCEVERSION: tl.getVariable("Build.SourceVersion") || "",
    BUILD_REASON: tl.getVariable("Build.Reason") || "",
    BUILD_SOURCEBRANCH: tl.getVariable("Build.SourceBranch") || "",
  };
  const args = ["version-pr", "--provider", "azure", "--title", prTitle, "--output", "json"];
  args.push("--base", versionPrBase());
  // Async, not execFileSync: a blocked event loop would hold up anything
  // else in this process while the CLI runs.
  return new Promise((resolve, reject) => {
    execFile(bin, args, { env, encoding: "utf8", maxBuffer: 16 * 1024 * 1024 }, (err, stdout, stderr) => {
      if (stderr) process.stderr.write(stderr);
      if (err) {
        if (/unrecognized subcommand 'version-pr'/.test(String(stderr))) {
          reject(new Error("Version PR mode needs changesetter 0.9.0 or newer; set the task's version input to 0.9.0 or later"));
          return;
        }
        // The CLI's own error line comes first; git's trailing "error: failed
        // to push some refs" would hide the reason.
        const lines = String(stderr || "").trim().split("\n");
        const first = lines.find((l) => l.startsWith("error: ")) || err.message;
        reject(new Error(first.replace(/^error: /, "")));
        return;
      }
      // Thrown inside this callback it would be an uncaught exception, not a
      // failed task.
      try {
        resolve(JSON.parse(stdout));
      } catch (parseErr) {
        reject(new Error(`changesetter version-pr printed no JSON: ${parseErr.message}`));
      }
    });
  });
}

// Not the branch being built: a pipeline that also runs on feature branches
// would open a version PR against each of them.
function versionPrBase() {
  return (tl.getInput("base", false) || "main").replace(/^refs\/heads\//, "");
}

async function versionPrRelease(binDir, prTitle) {
  const bin = path.join(binDir, "changesetter");

  tl.setVariable("released", "false");
  tl.setVariable("releases", "[]");

  // A PR validation build checks out the PR's unmerged code, and its
  // changesets would go into the version PR as if they had merged. `pr: none`
  // doesn't stop the builds a branch policy runs. The CLI checks this too;
  // checking here also covers a pinned CLI from before it did.
  const reason = tl.getVariable("Build.Reason") || "";
  const branch = tl.getVariable("Build.SourceBranch") || "";
  const base = versionPrBase();
  if (reason === "PullRequest" || (branch && branch !== `refs/heads/${base}`)) {
    const what = reason === "PullRequest" ? "a pull request build" : `a build of ${branch}`;
    console.log(`Version PR mode runs only for pushes to ${base}; this is ${what}, so it does nothing`);
    return;
  }

  exec(`git config user.name "Azure Pipelines"`);
  exec(`git config user.email "azuredevops@users.noreply.dev.azure.com"`);

  const result = await runVersionPr(bin, prTitle);
  const released = result.recovered ? result.released : result.tags;
  if (released.length > 0) {
    if (result.recovered) {
      check(git(["checkout", "--quiet", "--detach", result.commit]), "git checkout");
      console.log(`Released the tags on ${result.commit}, the version PR merge an earlier run didn't finish, and checked it out for the steps after this one`);
    }
    tl.setVariable("released", "true");
    tl.setVariable("releases", JSON.stringify(released.map(({ name, version, tag }) => ({ name, version, tag }))));
    tl.setVariable("version", released[0].version);
  }
  if (result.version_pr) {
    tl.setVariable("versionPrId", String(result.version_pr.id));
  }
}

async function run() {
  try {
    const version = tl.getInput("version", false) || "latest";
    const versionPr = tl.getBoolInput("versionPr", false);
    const versionPrTitle = tl.getInput("versionPrTitle", false) || "Next Release";

    const { binDir } = await install(version);
    tl.prependPath(binDir);

    if (versionPr) {
      await versionPrRelease(binDir, versionPrTitle);
    } else {
      await directRelease(binDir);
    }

    tl.setResult(tl.TaskResult.Succeeded, "Done");
  } catch (err) {
    tl.setResult(tl.TaskResult.Failed, err.message);
  }
}

module.exports = { run, versionPrRelease };

if (require.main === module) {
  run();
}
