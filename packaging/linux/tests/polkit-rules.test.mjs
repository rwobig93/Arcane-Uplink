// Behaviour test for crates/uplink-agent/dist/linux/50-arcane-uplink.rules
// (items 4-2, 12-4). Evaluates the rules file with a stand-in `polkit`
// object - the same addRule/lookup surface polkitd gives it - and asserts
// what the `arcane-uplink` account may and may not do. Also checks the
// defaults in dev.arcaneuplink.policy, which are all polkit 0.105 honours,
// against the action ids the agent asks for (crates/uplink-agent/src/authz.rs).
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
const AUTHZ = fileURLToPath(new URL('../../../crates/uplink-agent/src/authz.rs', import.meta.url));
const MANAGE_UNITS = 'org.freedesktop.systemd1.manage-units';
const UPDATE_UNIT = 'arcane-uplink-update.service';
const AGENT = 'arcane-uplink';

/** Loads the rules and returns `decide(actionId, details, user)`. */
function loadRules() {
  const rules = [];
  const polkit = {
    Result: { YES: 'yes', NO: 'no', AUTH_ADMIN: 'auth_admin', NOT_HANDLED: null },
    addRule: (rule) => rules.push(rule),
    log: () => {},
  };
  vm.runInNewContext(readFileSync(RULES, 'utf8'), { polkit }, { filename: RULES });
  return (actionId, details, user) => {
    const action = { id: actionId, lookup: (key) => details[key] };
    for (const rule of rules) {
      const result = rule(action, { user });
      if (result !== undefined && result !== null) return result;
    }
    return undefined;
  };
}

test('the rules file compiles as a plain script', () => {
  assert.doesNotThrow(() => new vm.Script(readFileSync(RULES, 'utf8'), { filename: RULES }));
});

test('the agent account may start the update helper', () => {
  const decide = loadRules();
  assert.equal(decide(MANAGE_UNITS, { unit: UPDATE_UNIT, verb: 'start' }, AGENT), 'yes');
});

test('no other verb on the update helper is granted', () => {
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
    assert.equal(decide(MANAGE_UNITS, { unit: UPDATE_UNIT, verb }, AGENT), undefined, String(verb));
  }
});

test('no other unit is granted', () => {
  const decide = loadRules();
  for (const unit of [
    'arcane-uplink-agent.service',
    'ssh.service',
    'arcane-uplink-update.service.d',
    'arcane-uplink-update@x.service',
    undefined,
  ]) {
    assert.equal(decide(MANAGE_UNITS, { unit, verb: 'start' }, AGENT), undefined, String(unit));
  }
});

test('no other user is granted', () => {
  const decide = loadRules();
  for (const user of ['root', 'alice', 'arcane-uplink2', undefined]) {
    assert.equal(
      decide(MANAGE_UNITS, { unit: UPDATE_UNIT, verb: 'start' }, user),
      undefined,
      String(user),
    );
    assert.equal(decide('org.freedesktop.policykit.check', {}, user), undefined, String(user));
  }
});

test('other systemd actions are not granted', () => {
  const decide = loadRules();
  for (const id of [
    'org.freedesktop.systemd1.manage-unit-files',
    'org.freedesktop.systemd1.reload-daemon',
    'org.freedesktop.systemd1.set-environment',
  ]) {
    assert.equal(decide(id, { unit: UPDATE_UNIT, verb: 'start' }, AGENT), undefined, id);
  }
});

test('the agent keeps the polkit check grant', () => {
  const decide = loadRules();
  assert.equal(decide('org.freedesktop.policykit.check', {}, AGENT), 'yes');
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

test('everyday changes need only an active session', () => {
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

test('the rules file leaves every agent action to the policy defaults', () => {
  const decide = loadRules();
  for (const id of Object.values(agentActionIds())) {
    for (const user of [AGENT, 'root', 'alice', undefined]) {
      assert.equal(decide(id, {}, user), undefined, `${id} for ${user}`);
    }
  }
});
