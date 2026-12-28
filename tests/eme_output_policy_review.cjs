// Exercise the actual embedded policy probe with no browser or license service.
// node --test tests/eme_output_policy_review.cjs
// Set ASTRA_EME_REVIEW_SOURCE to review a staged eme.rs.
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { test } = require('node:test');
const { Script } = require('node:vm');

const source = readFileSync(process.env.ASTRA_EME_REVIEW_SOURCE ?? 'crates/engine/src/eme.rs', 'utf8');
const code = source.match(/const PROBE: &str = r#"([\s\S]*?)"#;/)?.[1];
assert.ok(code, 'the production EME probe could not be extracted');
const probe = new Script(code, { filename: 'crates/engine/src/eme.rs:PROBE' });
const componentSystems = {
    widevine: 'com.widevine.alpha',
    playready: 'com.microsoft.playready.recommendation',
};
const clone = value => structuredClone(value);

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((fulfill, fail) => {
        resolve = fulfill;
        reject = fail;
    });
    return { promise, resolve, reject };
}

function fixture({
    outputs = [], allow = true, secure = true, select = clone, exposed = true, waitForKeys,
} = {}) {
    let now = 0;
    let timerId = 0;
    let playing = false;
    const timers = new Map();
    const requests = [];
    const policyCalls = [];
    const forbiddenCalls = [];
    let created = 0;
    let pending = 0;
    let peakPending = 0;
    const forbidden = name => () => { forbiddenCalls.push(name); };

    class MediaKeys {
        createSession = forbidden('createSession');
    }
    if (exposed) {
        MediaKeys.prototype.getStatusForPolicy = async function (policy) {
            assert.ok(this instanceof MediaKeys, 'the Web IDL method needs its MediaKeys receiver');
            const output = outputs[policyCalls.length];
            policyCalls.push(clone(policy));
            pending++;
            peakPending = Math.max(pending, peakPending);
            try {
                return await (typeof output === 'function' ? output() : output);
            } finally {
                pending--;
            }
        };
    }

    const check = probe.runInNewContext({
        isSecureContext: secure,
        document: {
            permissionsPolicy: { allowsFeature: name => name === 'encrypted-media' && allow },
            getElementsByTagName: tag => tag === 'audio' && playing ? [{ paused: false, ended: false }] : [],
        },
        navigator: {
            async requestMediaKeySystemAccess(keySystem, configs) {
                requests.push([keySystem, clone(configs)]);
                return {
                    keySystem,
                    getConfiguration: () => select(configs[0]),
                    async createMediaKeys() {
                        created++;
                        await waitForKeys;
                        return new MediaKeys();
                    },
                };
            },
        },
        MediaKeys,
        fetch: forbidden('fetch'),
        performance: { now: () => now },
        setTimeout(callback, delay) {
            timers.set(++timerId, { callback, expires: now + delay });
            return timerId;
        },
        clearTimeout: id => timers.delete(id),
    });
    return {
        check, requests, policyCalls, forbiddenCalls,
        play() { playing = true; },
        expire() {
            now = 3000;
            for (const [id, timer] of timers) {
                if (timer.expires <= now) {
                    timers.delete(id);
                    timer.callback();
                }
            }
        },
        get created() { return created; },
        get peakPending() { return peakPending; },
        get remainingTimers() { return timers.size; },
    };
}

function assertPolicies(result, first, second) {
    assert.equal(result.state, 'component');
    assert.equal(result.stage, 'initialization');
    assert.equal(result.status, 'initialized');
    assert.deepEqual(clone(result.outputPolicies), { hdcp14: first, hdcp22: second });
}

for (const [component, system] of Object.entries(componentSystems)) {
    test(`${component}: fixed thresholds are requested sequentially without a session`, async () => {
        const first = deferred();
        const fx = fixture({ outputs: [first.promise, 'output-downscaled'] });
        const result = fx.check(component);
        await new Promise(setImmediate);
        assert.deepEqual(fx.policyCalls, [{ minHdcpVersion: '1.4' }]);
        first.resolve('usable');
        assertPolicies(await result, 'usable', 'output-downscaled');
        assert.equal(fx.peakPending, 1);
        assert.deepEqual(fx.policyCalls, [{ minHdcpVersion: '1.4' }, { minHdcpVersion: '2.2' }]);
        assert.deepEqual(fx.requests, [[system, [{
            distinctiveIdentifier: 'not-allowed',
            persistentState: 'not-allowed',
            sessionTypes: ['temporary'],
            initDataTypes: ['cenc'],
            videoCapabilities: [{ contentType: 'video/mp4; codecs="avc1.42E01E"' }],
        }]]]);
        assert.equal(fx.created, 1);
        assert.equal(fx.remainingTimers, 0);
        assert.deepEqual(fx.forbiddenCalls, []);
    });
}

test('a late native completion cannot mutate the report or start the next query', async () => {
    const first = deferred();
    const fx = fixture({ outputs: [first.promise, 'usable'] });
    const check = fx.check('widevine');
    await new Promise(setImmediate);
    assert.equal(fx.policyCalls.length, 1);
    fx.expire();
    const result = await check;
    assertPolicies(result, 'timeout', 'queued');
    first.reject(new DOMException('vendor response', 'NotAllowedError'));
    await new Promise(setImmediate);
    assertPolicies(result, 'timeout', 'queued');
    assert.equal(fx.policyCalls.length, 1);
    assert.equal(fx.remainingTimers, 0);
});

test('a later stalled policy preserves the earlier independent outcome', async () => {
    const second = deferred();
    const fx = fixture({ outputs: ['output-restricted', second.promise] });
    const check = fx.check('playready');
    await new Promise(setImmediate);
    assert.equal(fx.policyCalls.length, 2);
    fx.expire();
    const result = await check;
    assertPolicies(result, 'output-restricted', 'timeout');
    second.resolve('usable');
    await new Promise(setImmediate);
    assertPolicies(result, 'output-restricted', 'timeout');
});

test('starting playback between the two queries suppresses the queued query', async () => {
    const first = deferred();
    const fx = fixture({ outputs: [first.promise, 'usable'] });
    const check = fx.check('playready');
    await new Promise(setImmediate);
    fx.play();
    first.resolve('output-restricted');
    assertPolicies(await check, 'output-restricted', 'deferred');
    assert.equal(fx.policyCalls.length, 1);
});

test('playback starting while MediaKeys initializes suppresses both policy queries', async () => {
    const keys = deferred();
    const fx = fixture({ outputs: ['usable', 'usable'], waitForKeys: keys.promise });
    const check = fx.check('widevine');
    await new Promise(setImmediate);
    assert.equal(fx.created, 1);
    fx.play();
    keys.resolve();
    assertPolicies(await check, 'deferred', 'deferred');
    assert.deepEqual(fx.policyCalls, []);
});

test('status and error redaction preserve denial and capability distinctions', async () => {
    const noPolicy = fixture({ exposed: false });
    assertPolicies(await noPolicy.check('widevine'), 'absent', 'absent');
    const unknown = fixture({ outputs: ['driver-specific detail', 'status-pending'] });
    assertPolicies(await unknown.check('playready'), 'unknown', 'status-pending');
    const unsupported = fixture({ outputs: [
        () => { throw new DOMException('driver-specific detail', 'NotSupportedError'); }, 'usable',
    ] });
    assertPolicies(await unsupported.check('widevine'), 'unsupported', 'usable');
    const denied = fixture({ outputs: [
        () => { throw new DOMException('driver-specific detail', 'SecurityError'); }, 'usable',
    ] });
    assertPolicies(await denied.check('playready'), 'denied', 'skipped-after-denial');
    assert.equal(denied.policyCalls.length, 1);
});

test('page and negotiated configuration guards preclude policy API calls', async () => {
    for (const [options, state] of [[{ allow: false }, 'policy'], [{ secure: false }, 'insecure']]) {
        const fx = fixture(options);
        assert.equal((await fx.check('widevine')).state, state);
        assert.deepEqual(fx.requests, []);
        assert.deepEqual(fx.policyCalls, []);
    }
    const invalid = fixture({
        select: requested => ({ ...requested, persistentState: 'required' }),
    });
    const result = await invalid.check('playready');
    assert.equal(result.stage, 'configuration');
    assert.equal(result.status, 'unknown');
    assert.equal(result.outputPolicies, undefined);
    assert.equal(invalid.created, 0);
    assert.deepEqual(invalid.policyCalls, []);

    const overview = fixture();
    assert.equal((await overview.check(null)).state, 'checked');
    assert.equal(overview.requests.length, 3);
    assert.equal(overview.created, 0);
    assert.deepEqual(overview.policyCalls, []);
});
