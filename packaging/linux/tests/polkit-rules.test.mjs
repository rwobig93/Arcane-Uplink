// Behaviour test for crates/uplink-agent/dist/linux/50-arcane-uplink.rules
// (items 4-2, 12-4). Evaluates the rules file with a stand-in `polkit`
// object - the same addRule/lookup surface polkitd gives it - and asserts
// what the `arcane-uplink` account may and may not do.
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

test('the agent keeps the polkit check grant (item 4-2)', () => {
  const decide = loadRules();
  assert.equal(decide('org.freedesktop.policykit.check', {}, AGENT), 'yes');
});
