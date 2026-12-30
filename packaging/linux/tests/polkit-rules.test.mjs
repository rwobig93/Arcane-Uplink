// Behaviour test for crates/uplink-agent/dist/linux/50-arcane-uplink.rules
// Evaluates the rules file with a stand-in `polkit`
// object - the same addRule/lookup/isInGroup surface polkitd gives it - and
// asserts what the `arcane-uplink` account and group may and may not do.
// Also checks dev.arcaneuplink.pkla, which is what polkit 0.105 reads instead,
// and the defaults and owner annotations in dev.arcaneuplink.policy against
// the action ids the agent asks for (crates/uplink-agent/src/authz.rs).
// Run: node --test packaging/linux/tests/polkit-rules.test.mjs
// (packaging/linux/verify-units.sh runs it).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const RULES = fileURLToPath(
  new URL('../../../crates/uplink-agent/dist/linux/50-arcane-uplink.rules', import.meta.url),
);
const POLICY = fileURLToPath(
  new URL('../../../crates/uplink-agent/dist/linux/dev.arcaneuplink.policy', import.meta.url),
);
const PKLA = fileURLToPath(
  new URL('../../../crates/uplink-agent/dist/linux/dev.arcaneuplink.pkla', import.meta.url),
);
const AUTHZ = fileURLToPath(new URL('../../../crates/uplink-agent/src/authz.rs', import.meta.url));
const MANAGE_UNITS = 'org.freedesktop.systemd1.manage-units';
const HELPER_UNITS = ['arcane-uplink-update.service', 'arcane-uplink-disk-setup.service'];
const AGENT = 'arcane-uplink';
const GROUP = 'arcane-uplink';
const CONFIGURE_EGRESS = 'dev.arcaneuplink.configure-egress';

/**
 * A polkit Subject: `isInGroup` matches `groups`, as polkitd's does. Session
 * state defaults to an active local session.
 */
function subjectOf(user, groups = [], session = {}) {
  return {
    user,
    groups,
    isInGroup: (name) => groups.includes(name),
    local: session.local ?? true,
    active: session.active ?? true,
  };
}

/**
 * Loads the rules and returns `decide(actionId, details, user, groups, session)`.
 * `user` may also be a full subject from `subjectOf`.
 */
function loadRules() {
  const rules = [];
  const polkit = {
    Result: { YES: 'yes', NO: 'no', AUTH_ADMIN: 'auth_admin', NOT_HANDLED: null },
    addRule: (rule) => rules.push(rule),
    log: () => {},
  };
  vm.runInNewContext(readFileSync(RULES, 'utf8'), { polkit }, { filename: RULES });
  return (actionId, details, user, groups = [], session = {}) => {
    const action = { id: actionId, lookup: (key) => details[key] };
    const subject = subjectOf(user, groups, session);
    for (const rule of rules) {
      const result = rule(action, subject);
      if (result !== undefined && result !== null) return result;
    }
    return undefined;
  };
}

test('the rules file compiles as a plain script', () => {
  assert.doesNotThrow(() => new vm.Script(readFileSync(RULES, 'utf8'), { filename: RULES }));
});

test('the agent account may start the root helpers', () => {
  const decide = loadRules();
  for (const unit of HELPER_UNITS) {
    assert.equal(decide(MANAGE_UNITS, { unit, verb: 'start' }, AGENT), 'yes', unit);
  }
});

test('no other verb on the root helpers is granted', () => {
  const decide = loadRules();
  for (const verb of [
    'stop',
    'restart',
    'try-restart',
    'reload',
    'reload-or-restart',
    'kill',
    'reset-failed',
    'set-property',
    undefined,
  ]) {
    for (const unit of HELPER_UNITS) {
      assert.equal(decide(MANAGE_UNITS, { unit, verb }, AGENT), undefined, `${unit} ${verb}`);
    }
  }
});

test('no other unit is granted', () => {
  const decide = loadRules();
  for (const unit of [
    'arcane-uplink-agent.service',
    'ssh.service',
    'arcane-uplink-update.service.d',
    'arcane-uplink-update@x.service',
    'arcane-uplink-disk-setup@x.service',
    'arcane-uplink-disk-setup.service.d',
    'arcane-uplink-smart.socket',
    'smartd.service',
    undefined,
  ]) {
    assert.equal(decide(MANAGE_UNITS, { unit, verb: 'start' }, AGENT), undefined, String(unit));
  }
});

test('no other user is granted', () => {
  const decide = loadRules();
  for (const user of ['root', 'alice', 'arcane-uplink2', undefined]) {
    for (const unit of HELPER_UNITS) {
      assert.equal(
        decide(MANAGE_UNITS, { unit, verb: 'start' }, user),
        undefined,
        `${unit} ${user}`,
      );
    }
  }
});

test('other systemd actions are not granted', () => {
  const decide = loadRules();
  for (const id of [
    'org.freedesktop.systemd1.manage-unit-files',
    'org.freedesktop.systemd1.reload-daemon',
    'org.freedesktop.systemd1.set-environment',
  ]) {
    for (const unit of HELPER_UNITS) {
      assert.equal(decide(id, { unit, verb: 'start' }, AGENT), undefined, id);
    }
  }
});

test('arcane-uplink group members make everyday changes from any session', () => {
  const decide = loadRules();
  for (const session of [
    { active: true, local: true },
    { active: false, local: true },
    { active: false, local: false },
  ]) {
    for (const groups of [[GROUP], ['users', GROUP, 'sudo']]) {
      assert.equal(
        decide(CONFIGURE_EGRESS, {}, 'alice', groups, session),
        'yes',
        JSON.stringify({ groups, session }),
      );
    }
  }
});

test('everyday changes are not granted outside the group', () => {
  const decide = loadRules();
  for (const groups of [[], ['users', 'sudo'], ['arcane-uplink2'], ['Arcane-Uplink']]) {
    for (const user of ['alice', 'root', AGENT, undefined]) {
      assert.equal(
        decide(CONFIGURE_EGRESS, {}, user, groups),
        undefined,
        `${user} in ${groups}`,
      );
    }
  }
});

test('group members get nothing beyond everyday changes', () => {
  const decide = loadRules();
  for (const id of [
    'dev.arcaneuplink.configure',
    'dev.arcaneuplink.act',
    'dev.arcaneuplink.inspect',
    'org.freedesktop.policykit.check',
    'org.freedesktop.policykit.exec',
    MANAGE_UNITS,
  ]) {
    assert.equal(
      decide(id, { unit: HELPER_UNITS[0], verb: 'start' }, 'alice', [GROUP]),
      undefined,
      id,
    );
  }
});

/** Parses each `<action id>` into its `{ allow_any, allow_inactive, allow_active }`. */
function loadPolicyDefaults() {
  const xml = readFileSync(POLICY, 'utf8').replace(/<!--[\s\S]*?-->/g, '');
  const actions = new Map();
  for (const [, id, body] of xml.matchAll(/<action id="([^"]+)">([\s\S]*?)<\/action>/g)) {
    const defaults = {};
    for (const key of ['allow_any', 'allow_inactive', 'allow_active']) {
      const match = body.match(new RegExp(`<${key}>\\s*([^<\\s]+)\\s*</${key}>`));
      defaults[key] = match ? match[1] : undefined;
    }
    actions.set(id, defaults);
  }
  return actions;
}

/** The agent's `POLKIT_ACTION_*` constants, by name. */
function agentActionIds() {
  const source = readFileSync(AUTHZ, 'utf8');
  return Object.fromEntries(
    [...source.matchAll(/pub const (POLKIT_ACTION_\w+): &str = "([^"]+)";/g)].map(
      ([, name, id]) => [name, id],
    ),
  );
}

test('every action the agent asks for is declared in the policy', () => {
  const actions = loadPolicyDefaults();
  const ids = agentActionIds();
  assert.deepEqual(Object.keys(ids).sort(), [
    'POLKIT_ACTION_ACT',
    'POLKIT_ACTION_CONFIGURE',
    'POLKIT_ACTION_CONFIGURE_EGRESS',
    'POLKIT_ACTION_INSPECT',
  ]);
  for (const [name, id] of Object.entries(ids)) {
    assert.ok(actions.has(id), `${name} (${id}) is not in dev.arcaneuplink.policy`);
  }
  assert.equal(actions.size, Object.keys(ids).length, 'the policy declares no unused actions');
});

test('without a rule, everyday changes fall back to an active session', () => {
  const ids = agentActionIds();
  assert.deepEqual(loadPolicyDefaults().get(ids.POLKIT_ACTION_CONFIGURE_EGRESS), {
    allow_any: 'no',
    allow_inactive: 'no',
    allow_active: 'yes',
  });
});

test('privileged changes keep auth_admin', () => {
  const ids = agentActionIds();
  assert.deepEqual(loadPolicyDefaults().get(ids.POLKIT_ACTION_CONFIGURE), {
    allow_any: 'no',
    allow_inactive: 'no',
    allow_active: 'auth_admin',
  });
});

test('entity actions and inspections keep an administrator approval briefly', () => {
  const actions = loadPolicyDefaults();
  const ids = agentActionIds();
  for (const name of ['POLKIT_ACTION_ACT', 'POLKIT_ACTION_INSPECT']) {
    assert.deepEqual(
      actions.get(ids[name]),
      { allow_any: 'no', allow_inactive: 'no', allow_active: 'auth_admin_keep' },
      name,
    );
  }
});

test('every action names the agent account as an owner', () => {
  // polkit refuses the agent's check of the app's process (another user)
  // unless the agent account owns the action.
  const xml = readFileSync(POLICY, 'utf8').replace(/<!--[\s\S]*?-->/g, '');
  const actions = [...xml.matchAll(/<action id="([^"]+)">([\s\S]*?)<\/action>/g)];
  assert.equal(actions.length, Object.keys(agentActionIds()).length);
  for (const [, id, body] of actions) {
    assert.match(
      body,
      /<annotate key="org\.freedesktop\.policykit\.owner">unix-user:arcane-uplink<\/annotate>/,
      id,
    );
  }
});

test('outside the group, the rules file leaves every agent action to the policy defaults', () => {
  const decide = loadRules();
  for (const id of Object.values(agentActionIds())) {
    for (const user of [AGENT, 'root', 'alice', undefined]) {
      assert.equal(decide(id, {}, user), undefined, `${id} for ${user}`);
    }
  }
});

/** Parses the .pkla key file into `[{ section, keys }]`, as GKeyFile does. */
function loadPkla() {
  const entries = [];
  for (const raw of readFileSync(PKLA, 'utf8').split('\n')) {
    const line = raw.trim();
    if (line === '' || line.startsWith('#')) continue;
    const section = line.match(/^\[(.+)\]$/);
    if (section) {
      entries.push({ section: section[1], keys: {} });
      continue;
    }
    const pair = line.match(/^([A-Za-z]+)=(.*)$/);
    assert.ok(pair, `unparseable .pkla line: ${line}`);
    assert.ok(entries.length > 0, `key before any section: ${line}`);
    entries.at(-1).keys[pair[1]] = pair[2];
  }
  return entries;
}

test('the .pkla grants polkit 0.105 exactly what the rules grant the group', () => {
  assert.ok(!readFileSync(PKLA, 'utf8').includes('\r'), 'the .pkla has LF line endings');
  assert.deepEqual(
    loadPkla().map((entry) => entry.keys),
    [
      {
        Identity: `unix-group:${GROUP}`,
        Action: CONFIGURE_EGRESS,
        ResultAny: 'yes',
        ResultInactive: 'yes',
        ResultActive: 'yes',
      },
    ],
  );
  const decide = loadRules();
  for (const id of Object.values(agentActionIds())) {
    const granted = decide(id, {}, 'alice', [GROUP], { active: false, local: false }) === 'yes';
    assert.equal(granted, id === CONFIGURE_EGRESS, id);
  }
});
