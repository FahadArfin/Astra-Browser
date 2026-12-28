// Exercise the embedded EME state machine without a browser or a license service.
// node tests/eme_probe_unit.cjs [path/to/eme.rs] [--baseline]
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { resolve } = require('node:path');
const { runInNewContext } = require('node:vm');

const arguments_ = process.argv.slice(2);
const sourcePath = resolve(arguments_.find(argument => !argument.startsWith('--'))
    ?? 'crates/engine/src/eme.rs');
const source = readFileSync(sourcePath, 'utf8');
const probe = source.match(/const PROBE: &str = r#"([\s\S]*?)"#;/)?.[1];
assert.ok(probe, 'could not extract the production EME probe');

const flush = () => new Promise(resolve => setImmediate(resolve));
const readJson = bytes => JSON.parse(new TextDecoder().decode(bytes));
const json = value => new TextEncoder().encode(JSON.stringify(value));
const clearKey = 'org.w3.clearkey';

function gate() {
    let release;
    const promise = new Promise(resolve => { release = resolve; });
    return { promise, release };
}

function fixture(options = {}) {
    const calls = { requests: [], keys: 0, sessions: [], updates: [], closes: 0, policies: [] };
    const timers = new Map();
    const waits = { access: gate(), keys: gate(), generate: gate(), update: gate(), closed: gate() };
    let nextTimer = 0;
    let clock = 0;
    let keyId;

    class KeyStatuses extends Map {
        get(key) {
            return [...this.entries()].find(([id]) => Buffer.from(id).equals(Buffer.from(key)))?.[1];
        }
        has(key) { return this.get(key) !== undefined; }
    }

    class Session extends EventTarget {
        keyStatuses = new KeyStatuses();
        closed = waits.closed.promise;

        async generateRequest(type, data) {
            assert.equal(type, 'keyids');
            const init = readJson(data);
            assert.deepEqual(Object.keys(init), ['kids']);
            assert.equal(init.kids.length, 1);
            [keyId] = init.kids;
            assert.equal(keyId, 'AAECAwQFBgcICQoLDA0ODw');
            if (options.generatePending) await waits.generate.promise;
            queueMicrotask(() => {
                if (options.omitMessage) return;
                const event = new Event('message');
                event.messageType = options.messageType ?? 'license-request';
                event.message = options.malformedMessage ? Uint8Array.of(0xff).buffer : json({
                    kids: options.wrongId ? ['BBBBBBBBBBBBBBBBBBBBBA'] : [keyId],
                    type: options.messageSessionType ?? 'temporary',
                }).buffer;
                this.dispatchEvent(event);
            });
        }

        async update(data) {
            const body = readJson(data);
            calls.updates.push(body);
            assert.equal(body.type, 'temporary');
            assert.equal(body.keys.length, 1);
            const [key] = body.keys;
            assert.equal(key.kty, 'oct');
            assert.equal(key.kid, keyId);
            assert.equal(key.k, 'EBESExQVFhcYGRobHB0eHw');
            if (options.updatePending) await waits.update.promise;
            queueMicrotask(() => {
                if (options.omitStatus) return;
                const id = options.statusWrongId ? Buffer.alloc(16, 0xb1) : Buffer.from(keyId, 'base64url');
                this.keyStatuses.set(Uint8Array.from(id).buffer, options.keyStatus ?? 'usable');
                this.dispatchEvent(new Event('keystatuseschange'));
            });
        }

        async close() {
            calls.closes++;
            if (options.closeError) throw new DOMException('', 'InvalidStateError');
            if (!options.closedPending) waits.closed.release();
        }
    }

    class MediaKeys {
        createSession(type) {
            calls.sessions.push(type);
            return new Session();
        }
    }
    if (options.outputPolicy) {
        MediaKeys.prototype.getStatusForPolicy = function ({ minHdcpVersion }) {
            calls.policies.push(minHdcpVersion);
            return options.outputPolicy(minHdcpVersion);
        };
    }

    const context = {
        isSecureContext: options.secure !== false,
        document: {
            permissionsPolicy: { allowsFeature: name => name === 'encrypted-media' && options.allowed !== false },
            getElementsByTagName: () => (options.isPlaying?.() ?? options.playing)
                ? [{ paused: false, ended: false }] : [],
        },
        navigator: {
            async requestMediaKeySystemAccess(keySystem, configurations) {
                const [requested] = configurations;
                calls.requests.push({ keySystem, requested: structuredClone(requested) });
                if (options.accessPending) await waits.access.promise;
                const selected = options.selected ? options.selected(structuredClone(requested)) : requested;
                return {
                    keySystem,
                    getConfiguration: () => selected,
                    async createMediaKeys() {
                        calls.keys++;
                        if (options.keysPending) await waits.keys.promise;
                        return new MediaKeys();
                    },
                };
            },
        },
        MediaKeys,
        ArrayBuffer,
        Uint8Array,
        Blob,
        AbortController,
        TextDecoder,
        TextEncoder,
        atob,
        btoa,
        performance: { now: () => clock },
        setTimeout(callback, delay) {
            const id = ++nextTimer;
            timers.set(id, { callback, due: clock + delay });
            return id;
        },
        clearTimeout(id) { timers.delete(id); },
    };
    return {
        calls,
        waits,
        run: component => runInNewContext(probe, context)(component),
        expire() {
            clock = 5000;
            for (const [id, timer] of timers) {
                if (timer.due > clock) continue;
                timers.delete(id);
                timer.callback();
            }
        },
        get timerCount() { return timers.size; },
    };
}

async function verifyBaseline() {
    for (const [options, state] of [[{ secure: false }, 'insecure'], [{ allowed: false }, 'policy']]) {
        const page = fixture(options);
        assert.equal((await page.run('clearkey')).state, state);
        assert.equal(page.calls.requests.length, 0);
        assert.equal(page.timerCount, 0);
    }
    const playing = fixture({ playing: true });
    assert.equal((await playing.run('clearkey')).status, 'deferred');
    assert.equal(playing.calls.requests.length, 0);

    const overview = fixture();
    const result = await overview.run(null);
    assert.equal(result.state, 'checked');
    assert.equal(result.clearkey, 'accepted');
    assert.equal(overview.calls.requests.length, 3);
    assert.equal(overview.calls.keys, 0);
    assert.equal(overview.timerCount, 0);

    for (const component of ['widevine', 'playready']) {
        const page = fixture();
        const result = await page.run(component);
        assert.equal(result.stage, 'initialization');
        assert.equal(result.status, 'initialized');
        assert.equal(page.calls.keys, 1);
        assert.deepEqual(page.calls.sessions, []);
        assert.equal(page.timerCount, 0);
        assert.deepEqual(page.calls.requests[0].requested.initDataTypes, ['cenc']);
    }
}

async function finish(page, deadline = false, component = 'clearkey') {
    let result;
    const check = page.run(component).then(value => { result = value; });
    await flush();
    if (deadline) {
        assert.equal(result, undefined, 'must wait for the queued outcome or deadline');
        page.expire();
        await flush();
    }
    assert.ok(result, 'the component probe did not settle');
    await check;
    assert.equal(page.timerCount, 0);
    return result;
}

async function verifyOutputProtection() {
    const missingApi = fixture();
    const unavailable = await finish(missingApi, false, 'playready');
    assert.deepEqual(structuredClone(unavailable.outputPolicies), { hdcp14: 'absent', hdcp22: 'absent' });

    const twoOutcomes = fixture({
        outputPolicy: version => Promise.resolve(version === '1.4' ? 'usable' : 'output-restricted'),
    });
    const report = await finish(twoOutcomes, false, 'widevine');
    assert.equal(report.status, 'initialized');
    assert.deepEqual(structuredClone(report.outputPolicies), { hdcp14: 'usable', hdcp22: 'output-restricted' });
    assert.deepEqual(twoOutcomes.calls.policies, ['1.4', '2.2']);
    assert.deepEqual(twoOutcomes.calls.sessions, []);

    const denied = fixture({ outputPolicy: () => Promise.reject(new DOMException('', 'NotAllowedError')) });
    assert.deepEqual(structuredClone((await finish(denied, false, 'playready')).outputPolicies), {
        hdcp14: 'denied', hdcp22: 'skipped-after-denial',
    });
    assert.deepEqual(denied.calls.policies, ['1.4']);

    const pending = gate();
    const stalled = fixture({ outputPolicy: () => pending.promise });
    const timedOut = await finish(stalled, true, 'playready');
    assert.deepEqual(structuredClone(timedOut.outputPolicies), { hdcp14: 'timeout', hdcp22: 'queued' });
    pending.release('usable');
    await flush();
    assert.deepEqual(stalled.calls.policies, ['1.4'], 'a late policy reply must not start another query');
    assert.deepEqual(structuredClone(timedOut.outputPolicies), { hdcp14: 'timeout', hdcp22: 'queued' });

    const slowHigherPolicy = fixture({
        outputPolicy: version => version === '1.4' ? Promise.resolve('usable') : gate().promise,
    });
    assert.deepEqual(structuredClone((await finish(slowHigherPolicy, true, 'playready')).outputPolicies), {
        hdcp14: 'usable', hdcp22: 'timeout',
    });

    let playing = false;
    const playingMidCheck = fixture({
        isPlaying: () => playing,
        outputPolicy: () => {
            playing = true;
            return Promise.resolve('output-downscaled');
        },
    });
    assert.deepEqual(structuredClone((await finish(playingMidCheck, false, 'widevine')).outputPolicies), {
        hdcp14: 'output-downscaled', hdcp22: 'deferred',
    });
    assert.deepEqual(playingMidCheck.calls.policies, ['1.4']);

    const clearKeyOnly = fixture({ outputPolicy: () => assert.fail('Clear Key must not query output policy') });
    assert.equal((await finish(clearKeyOnly)).outputPolicies, undefined);
}

async function verifyClearKey() {
    const passing = fixture();
    const result = await finish(passing);
    assert.equal(result.stage, 'temporary-session');
    assert.equal(result.status, 'usable');
    assert.deepEqual(passing.calls.requests, [{
        keySystem: clearKey,
        requested: {
            distinctiveIdentifier: 'not-allowed',
            persistentState: 'not-allowed',
            sessionTypes: ['temporary'],
            initDataTypes: ['keyids'],
            videoCapabilities: [{ contentType: 'video/mp4; codecs="avc1.42E01E"' }],
        },
    }]);
    assert.deepEqual(passing.calls.sessions, ['temporary']);
    assert.equal(passing.calls.updates.length, 1);
    assert.equal(passing.calls.closes, 1);

    const persistence = fixture({ selected: requested => ({ ...requested, persistentState: 'required' }) });
    assert.equal((await finish(persistence)).status, 'unknown');
    assert.equal(persistence.calls.keys, 0);

    for (const options of [
        { wrongId: true }, { malformedMessage: true },
        { messageType: 'license-renewal' }, { messageSessionType: 'persistent-license' },
    ]) {
        const page = fixture(options);
        assert.equal((await finish(page)).status, 'unexpected-request');
        assert.equal(page.calls.updates.length, 0);
        assert.equal(page.calls.closes, 1);
    }

    for (const options of [{ statusWrongId: true }, { keyStatus: 'output-restricted' }]) {
        const page = fixture(options);
        assert.equal((await finish(page)).status, 'key-unusable');
        assert.equal(page.calls.closes, 1);
    }

    const closedError = fixture({ closeError: true });
    assert.notEqual((await finish(closedError)).status, 'usable');
    assert.equal(closedError.calls.closes, 1);

    for (const [name, options, onTimeout, delayed] of [
        ['access', { accessPending: true }, 0, false],
        ['keys', { keysPending: true }, 0, false],
        ['generate', { generatePending: true }, 0, true],
        ['closed', { closedPending: true }, 1, true],
    ]) {
        const page = fixture(options);
        assert.equal((await finish(page, true)).status, 'timeout');
        assert.equal(page.calls.closes, onTimeout);
        const updates = page.calls.updates.length;
        page.waits[name].release();
        await flush();
        assert.equal(page.calls.updates.length, updates, 'late work cannot issue a key update');
        assert.equal(page.calls.closes, delayed ? 1 : 0);
    }

    for (const options of [{ omitMessage: true }, { omitStatus: true }]) {
        const page = fixture(options);
        assert.equal((await finish(page, true)).status, 'timeout');
        assert.equal(page.calls.closes, 1);
    }

    const updating = fixture({ updatePending: true });
    assert.equal((await finish(updating, true)).status, 'timeout');
    assert.equal(updating.calls.updates.length, 1);
    assert.equal(updating.calls.closes, 1, 'an opened session must begin closing when a native update hangs');
    updating.waits.update.release();
    await flush();
    assert.equal(updating.calls.closes, 1, 'the late update must not cause a second close');
}

async function main() {
    await verifyBaseline();
    console.log('PASS  EME policy and existing component boundaries');
    if (arguments_.includes('--baseline')) return;
    await verifyClearKey();
    console.log('PASS  Clear Key self-test state machine');
    await verifyOutputProtection();
    console.log('PASS  EME output policy state machine');
}

main().catch(error => {
    console.error(error);
    process.exitCode = 1;
});
