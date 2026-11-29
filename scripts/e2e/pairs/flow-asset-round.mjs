import path from 'node:path';
import { compareLanes, equal, flowLane, marker, packageArgs, packageReceipt, requireThat, runTime, timestamp } from './flow-budget.mjs';

const resume = 'flow-asset-round-resume';
const gate = 'flow-asset-round-gate';
export const scenarios = Object.freeze([resume, gate]);

const summary = 'Make the shelf support check explicit';
const owner = 'accepted shelf support';
const question = "Record the owner's one-line verdict for this exact round.";
const turns = ['write', 'review 1'];
const initial = { method: 'timber', rounds: [] };
const resumeAssertions = [
  'the parent stopped just after recording the ledger row',
  'one round awaits its owner',
  'another CLI process sees the same pending round',
  'the child model steps ran once',
  'the owner verdict is attached to this run',
  'owner acceptance closes exactly one round',
  'the ledger holds the exact verdict',
  'acceptance never starts the child again',
];
const gateAssertions = [
  'the look stage needs a selected look method',
  'an earlier acceptance does not reset the limit under a new method',
  'the refusal identifies the current method',
  'an unjudged prior round spends no model turns',
];
const refused = [
  [2, initial, 'The owner must choose a method for this stage first.'],
  [2, {
    method: 'timber', lookMethod: { afterRound: 1, name: 'split wood' }, rounds: [
      { n: 1, owner: 'accepted blockout' }, { n: 2, owner: 'revise' },
      { n: 3, owner: 'revise' }, { n: 4, owner: 'revise' },
    ],
  }, 'Three rounds since this method were tried without acceptance. Record a new method before continuing.'],
  [1, { method: 'timber', rounds: [{ n: 1, owner: null }] }, 'The owner still needs to judge the previous asset round.'],
];

// The parent canonicalizes its ledger and the repo supplied to its child.
// Preserve the form of those paths while checking the exact fixture destination.
function canonicalForm(file, actual) {
  if (actual === file) return '';
  equal(actual, path.toNamespacedPath(file), 'canonical ledger path');
  return 'verbatim ';
}

function normalize(record, exe, rust) {
  const resumes = record.scenario === resume;
  const lane = flowLane(record, exe, rust, resumes ? resumeAssertions : gateAssertions);
  const args = path.join(lane.dir, 'asset.json');
  const ledger = path.join(lane.repo, 'asset.ledger.json');
  const tmp = path.join(lane.dir, 'asset-output');
  let childArgs;
  function start(stage, before, code) {
    lane.observe('assetPlanBeforeStart', value => {
      requireThat(Array.isArray(value), 'asset plan bytes');
      const parsed = JSON.parse(Buffer.from(value).toString('utf8'));
      const file = packageArgs(parsed?.package, lane);
      childArgs ??= file;
      equal(file, childArgs, 'reused child args path');
      const plan = { repo: lane.repo, ledger, tmp, label: 'shelf', stage, summary, package: childArgs };
      equal(value, [...Buffer.from(JSON.stringify(plan))], 'asset plan bytes');
      return { ...plan, repo: marker('repo'), ledger: marker('ledger'), tmp: marker('asset output'), package: marker('package args') };
    });
    lane.observeBytes('ledgerBeforeStart', JSON.stringify(before, null, 1) + '\n');
    return lane.flow(['asset-round', '--args', args], ['asset-round', '--args', marker('asset args')], code);
  }
  if (!resumes) {
    for (const [stage, before, reason] of refused) {
      const step = start(stage, before, 2);
      step.json(data => equal(data, { workflow: 'asset-round', approved: false, refused: reason }, 'asset gate refusal'));
      step.progress();
    }
    lane.observe('stepsAfterRefusal', value => equal(value, [], 'refusal spent model turns'));
    return lane.result();
  }

  const cut = start(1, initial, 75);
  cut.empty();
  let row;
  let run;
  let started;
  let finished;
  lane.observe('ledgerAfterCut', value => {
    row = value?.rounds?.[0];
    run = row?.runId;
    const created = runTime(run, 'asset run ID');
    started = timestamp(row.startedAt, 'asset round start');
    finished = timestamp(row.finishedAt, 'asset round finish');
    requireThat(started >= created && started - created < 120000 && finished >= started, 'asset ledger time order');
    equal(value, { method: 'timber', rounds: [{
      n: 1, runId: run, label: 'shelf', stage: 1, change: summary, startedAt: row.startedAt, finishedAt: row.finishedAt,
      stoppedAt: null, frames: [], owner: null, rubric: null,
    }] }, 'ledger pending round');
    return { ...value, rounds: [{ ...row, runId: marker('asset run'), startedAt: marker('started'), finishedAt: marker('finished') }] };
  });

  const replay = ['asset-round', '--resume', run];
  const boundReplay = ['asset-round', '--resume', marker('asset run')];
  const waiting = lane.flow(replay, boundReplay, 2);
  let pending;
  let child;
  function parentReceipt(data, bind, accepted) {
    const { package: pkg, ...parent } = data;
    const form = canonicalForm(ledger, parent.ledger);
    equal(parent, {
      runId: run, workflow: 'asset-round', version: '1', round: 1,
      ledger: form ? path.toNamespacedPath(ledger) : ledger, journal: lane.journal(run), acceptedPrefix: 'accepted',
      approved: accepted, frames: row.frames, stoppedAt: row.stoppedAt,
      ...(accepted ? { owner } : { status: 'waiting', question }),
    }, accepted ? 'accepted owner receipt' : 'waiting owner receipt');
    equal(Object.keys(pkg ?? {}).sort(), ['ok', 'output', 'runId'], 'asset child fields');
    equal(pkg.ok, true, 'asset child outcome');
    const childTime = runTime(pkg.runId, 'asset child run ID');
    requireThat(pkg.runId !== run && childTime >= Math.floor(started / 1000) * 1000 && childTime <= finished, 'asset child run order');
    bind(['runId'], run, 'asset run');
    bind(['journal'], lane.journal(run), 'asset journal');
    bind(['ledger'], parent.ledger, `${form}ledger`);
    bind(['package', 'runId'], pkg.runId, 'package run');
    packageReceipt(pkg.output, bind, lane, {
      run: pkg.runId, mode: 'expert', outcome: 'published', prefix: ['package', 'output'],
      repo: form ? path.toNamespacedPath(lane.repo) : lane.repo,
    });
  }
  waiting.json((data, bind) => {
    parentReceipt(data, bind, false);
    child = data.package.runId;
    pending = data;
  });
  cut.progress(child, turns, 'asset ledger');
  waiting.progress();
  lane.observe('stepsWhileWaiting', value => equal(value, turns, 'waiting child steps'));

  const answer = path.join(lane.dir, 'owner.txt');
  const reply = lane.flow(['reply', run, '--file', answer], ['reply', marker('asset run'), '--file', marker('owner file')], 0);
  reply.json((data, bind) => {
    const resumeCommand = `zodchi flow asset-round --resume ${run} --detach`;
    equal(data, { runId: run, status: 'ready', step: 'owner verdict', answeredQuestions: [1], ready: true, resumeCommand }, 'owner reply receipt');
    bind(['runId'], run, 'asset run');
    bind(['resumeCommand'], resumeCommand, 'asset resume command');
  });
  reply.progress();

  const done = lane.flow(replay, boundReplay, 0);
  done.json((data, bind) => {
    parentReceipt(data, bind, true);
    equal(data.ledger, pending.ledger, 'acceptance reused ledger path');
    equal(data.package, pending.package, 'acceptance reused child receipt');
  });
  done.progress();
  lane.observe('ledgerAfterAcceptance', value => {
    equal(value, { method: 'timber', rounds: [{ ...row, owner }] }, 'ledger accepted round');
    return marker('same round accepted');
  });
  lane.observe('ownerAfterAcceptance', value => equal(value, owner, 'exact owner verdict'));
  lane.observe('stepsAfterAcceptance', value => equal(value, turns, 'accepted child steps'));
  return lane.result();
}

export function compare(left, right, nodeExe, rustExe) {
  compareLanes(left, right, nodeExe, rustExe, scenarios, normalize);
}
