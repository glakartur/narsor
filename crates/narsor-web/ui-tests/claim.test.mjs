// Checks of the first step after the interface connects (U9): what
// `whoami` leads to, and the texts of a refused claim and of an owner rule
// the token does not match.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { ApiError } from '../ui/js/api.js';
import { CLAIM_REFUSED, claimErrorText, startStep } from '../ui/js/ui/claim.js';
import { reasonText } from '../ui/js/ui/signin.js';

const RULE = { claim: 'email', match: 'exact', your_value: 'eve@example.com', bound: false };

test('whoami decides between the application, the claim form and the sign-in form', () => {
  const cases = [
    [{ owner: true, claimed: true }, { step: 'app' }],
    [null, { step: 'app' }],
    [{ owner: false, claimed: false }, { step: 'claim' }],
    [{ owner: false, claimed: true }, { step: 'signin', reason: 'forbidden' }],
    [
      { owner: false, claimed: false, owner_rule: RULE },
      { step: 'signin', reason: { kind: 'assigned', claim: 'email', value: 'eve@example.com' } },
    ],
  ];
  for (const [whoami, expected] of cases) {
    assert.deepEqual(startStep(whoami), expected, JSON.stringify(whoami));
  }
});

test('an owner rule the token does not match names the claim and the value of the token', () => {
  const { reason } = startStep({ owner: false, claimed: true, owner_rule: RULE });
  assert.equal(
    reasonText(reason),
    'This instance is assigned to another identity. Your email is eve@example.com. Send it to the administrator.',
  );
  const missing = startStep({ owner: false, claimed: false, owner_rule: { ...RULE, your_value: undefined } });
  assert.match(reasonText(missing.reason), /Your token has no email claim\./);
});

test('a refused claim asks for the current code', () => {
  assert.equal(claimErrorText(new ApiError({ status: 403, kind: 'forbidden' })), CLAIM_REFUSED);
  assert.match(claimErrorText(new ApiError({ kind: 'unavailable', message: 'no network' })), /no network/);
});
