const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const changes = [];
class Element {
    constructor(localName, attributes = {}, parent = null) {
        this.localName = localName;
        this.attributes = new Map(Object.entries(attributes));
        this.parent = parent;
        this.children = [];
        this.nodeType = 1;
        this.isConnected = true;
        parent?.children.push(this);
    }
    get childElementCount() { return this.children.length; }
    querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
    get parentElement() { return this.parent; }
    matches(selector) {
        return selector.split(', ').some(part => {
            const parts = part.split(' ');
            const leaf = parts.pop();
            const match = /^(\w+)?(?:\[([^=]+)="([^"]+)"\])?(?::not\(\[(\w+)\]\))?$/.exec(leaf);
            assert.ok(match, part);
            const [, tag, name, value, absent] = match;
            return (!tag || this.localName === tag) && (!name || this.getAttribute(name) === value) &&
                (!absent || !this.hasAttribute(absent)) &&
                (!parts.length || this.parent?.closest(parts.join(' ')));
        });
    }
    closest(selector) {
        this.closestChecks = (this.closestChecks ?? 0) + 1;
        return this.matches(selector) ? this : this.parent?.closest(selector) ?? null;
    }
    *descendants() {
        for (const child of this.children) {
            yield child;
            yield* child.descendants();
        }
    }
    querySelectorAll(selector) {
        this.queries = (this.queries ?? 0) + 1;
        return [...this.descendants()].filter(node => node.matches(selector));
    }
    getAttribute(name) { return this.attributes.get(name) ?? null; }
    hasAttribute(name) { return this.attributes.has(name); }
    setAttribute(name, value) { this.attributes.set(name, value); this.mutated(name); }
    removeAttribute(name) { if (this.attributes.delete(name)) this.mutated(name); }
    mutated(name) {
        if (observer?.targets.get(this)?.attributeFilter?.includes(name)) changes.push({type: 'attributes', target: this});
    }
    pause() { this.paused = true; }
}

const events = new Map();
const addEventListener = (type, callback, options) => events.set(type, {callback, options});
function dispatch(type, target, fields = {}) {
    const listener = events.get(type);
    if (!listener.options.signal.aborted) listener.callback({type, target, isTrusted: true, ...fields});
}

let observer;
class MutationObserver {
    constructor(callback) { this.callback = callback; observer = this; }
    targets = new WeakMap();
    observe(node, options) { this.targets.set(node, options); }
    disconnect() { this.targets = new WeakMap(); }
}
function flushChanges() {
    for (let pass = 0; changes.length; pass++) {
        assert.ok(pass < 3, 'media hints must settle');
        observer.callback(changes.splice(0));
    }
}
function added(node) {
    changes.push({type: 'childList', addedNodes: [node], removedNodes: []});
    flushChanges();
}
function detach(node) {
    node.parent.children.splice(node.parent.children.indexOf(node), 1);
    node.parent = null;
    node.isConnected = false;
    for (const descendant of node.descendants()) descendant.isConnected = false;
    changes.push({type: 'childList', addedNodes: [], removedNodes: [node]});
}

const root = new Element('body');
const tweet = new Element('article', {'data-testid': 'tweet'}, root);
const photo = new Element('div', {'data-testid': 'tweetPhoto'}, tweet);
const images = Array.from({length: 192}, () => new Element('img', {}, photo));
const player = new Element('div', {'data-testid': 'videoPlayer'}, tweet);
const play = new Element('button', {'data-testid': 'playButton'}, player);
function makeVideo(parent, src = '/clip.mp4') {
    return Object.assign(new Element('video', {src, autoplay: '', preload: 'auto'}, parent),
        {muted: true, paused: false, volume: 1});
}
const video = makeVideo(player);
video.loading = '';
const dialog = new Element('div', {role: 'dialog'}, tweet);
const viewer = makeVideo(dialog);
const viewerPhoto = new Element('div', {'data-testid': 'tweetPhoto'}, dialog);
const fullImage = new Element('img', {src: '/full.jpg'}, viewerPhoto);
const document = {documentElement: root, hidden: true, addEventListener};
let now = 0;
class MediaSource { readyState = 'closed'; }
let nextURL = 0;
const createObjectURL = () => 'blob:https://x.com/' + (++nextURL);
const revokeObjectURL = () => {};
const urls = {createObjectURL, revokeObjectURL};
let distance, serial = 0;
const timers = new Map();
class IntersectionObserver {
    constructor(callback) { distance = this; this.callback = callback; this.nodes = new Set(); }
    observe(node) { this.nodes.add(node); }
    unobserve(node) { this.nodes.delete(node); }
    disconnect() { this.nodes.clear(); }
    move(target, isIntersecting) { this.callback([{target, isIntersecting}]); }
}
vm.runInNewContext(fs.readFileSync(path.join(__dirname, '../crates/engine/src/lightweight_x.js'), 'utf8'), {
    document, window: {addEventListener, URL: urls, MediaSource, location: {origin: 'https://x.com'}},
    Element, MutationObserver, AbortController,
    IntersectionObserver, innerHeight: 720,
    setTimeout(fn) { timers.set(++serial, fn); return serial; },
    clearTimeout(id) { timers.delete(id); },
    performance: {now: () => now}, Node: {ELEMENT_NODE: 1},
});
flushChanges();

assert.equal(observer.targets.get(document).attributeFilter, undefined);
assert.ok(observer.targets.get(video).attributeFilter.includes('src'));
assert.equal(video.paused, true);
assert.equal(video.getAttribute('preload'), 'none');
assert.equal(video.hasAttribute('autoplay'), false);
assert.equal(video.getAttribute('loading'), 'lazy');
assert.equal(video.getAttribute('src'), '/clip.mp4');
assert.equal(viewer.paused, false);
assert.equal(fullImage.getAttribute('src'), '/full.jpg');
assert.equal(fullImage.hasAttribute('loading'), false);
assert.equal(fullImage.hasAttribute('decoding'), false);
assert.equal(images[0].hasAttribute('loading'), false);
assert.equal(images[0].hasAttribute('decoding'), false);
assert.equal(images[1].getAttribute('loading'), 'lazy');
assert.equal(images[1].getAttribute('decoding'), 'async');

const videoScopeChecks = video.closestChecks;
const photoScopeChecks = images[1].closestChecks;
const avatarWrapper = new Element('div', {}, tweet);
const avatar = new Element('img', {src: '/avatar.png'}, avatarWrapper);
added(avatarWrapper);
detach(avatarWrapper);
flushChanges();
assert.equal(avatar.getAttribute('src'), '/avatar.png');
assert.equal(video.closestChecks, videoScopeChecks, 'unrelated image removal must not recheck video scope');
assert.equal(images[1].closestChecks, photoScopeChecks, 'unrelated image removal must not recheck photo scope');

const movedPhoto = images[1];
detach(movedPhoto);
movedPhoto.parent = root;
movedPhoto.isConnected = true;
root.children.push(movedPhoto);
added(movedPhoto);
assert.equal(movedPhoto.hasAttribute('loading'), false, 'a reparented photo must restore its loading hint');
assert.equal(movedPhoto.hasAttribute('decoding'), false, 'a reparented photo must restore its decoding hint');

video.setAttribute('autoplay', '');
video.setAttribute('preload', 'metadata');
flushChanges();
assert.equal(video.getAttribute('preload'), 'none');
assert.equal(video.hasAttribute('autoplay'), false);
dispatch('click', play, {isTrusted: false});
video.paused = false;
dispatch('play', video);
assert.equal(video.paused, true);

dispatch('keydown', play, {key: 'Enter'});
video.paused = false;
dispatch('play', video);
now = 4000;
dispatch('visibilitychange', document);
assert.equal(video.paused, false);
assert.equal(video.getAttribute('preload'), 'metadata');
assert.equal(video.hasAttribute('loading'), false);
video.setAttribute('src', '/recycled.mp4');
dispatch('play', video);
assert.equal(video.paused, true);

document.pictureInPictureElement = video;
dispatch('enterpictureinpicture', video);
video.paused = false;
dispatch('play', video);
assert.equal(video.paused, false);
document.pictureInPictureElement = null;
dispatch('leavepictureinpicture', video);
assert.equal(video.paused, true);

const deferred = new Element('div', {'data-testid': 'videoPlayer'}, tweet);
const deferredPlay = new Element('button', {'data-testid': 'playButton'}, deferred);
dispatch('click', deferredPlay, {detail: 0});
const component = new Element('div', {'data-testid': 'videoComponent'}, deferred);
const lateVideo = makeVideo(component);
added(component);
assert.equal(lateVideo.paused, false);
assert.equal(lateVideo.hasAttribute('loading'), false);

const appended = new Element('article', {'data-testid': 'tweet'}, root);
const branch = new Element('div', {}, appended);
const appendedVideo = makeVideo(branch);
appendedVideo.loading = 'eager';
appendedVideo.setAttribute('loading', 'eager');
const appendedPhoto = new Element('div', {'data-testid': 'tweetPhoto'}, branch);
for (let index = 0; index < 65; index++) {
    const node = new Element('div', {}, root);
    changes.push({type: 'childList', addedNodes: [node], removedNodes: []});
}
const lastEmptyNode = root.children.at(-1);
changes.push({type: 'childList', addedNodes: [branch, appended], removedNodes: []});
const rootQueries = root.queries;
flushChanges();
assert.equal(root.queries, rootQueries);
assert.equal(lastEmptyNode.queries, undefined, 'empty additions must skip the descendant query');
assert.equal(appended.queries, 1);
assert.equal(branch.queries, undefined);
assert.equal(appendedVideo.paused, true);
assert.equal(appendedVideo.getAttribute('loading'), 'eager');
// Free a photo slot to exercise restoration on an image inserted during churn.
detach(images.at(-1));
flushChanges();
assert.equal(images.at(-1).hasAttribute('loading'), false);
assert.equal(images.at(-1).hasAttribute('decoding'), false);
const authoredImage = {loading: 'eager', src: '/photo.jpg', srcset: '/photo.jpg 1x, /photo-large.jpg 2x',
    width: '640', height: '360'};
const appendedImage = new Element('img', authoredImage, appendedPhoto);
added(appendedImage);
assert.equal(appendedImage.getAttribute('decoding'), 'async');
for (const [attribute, value] of Object.entries(authoredImage)) {
    assert.equal(appendedImage.getAttribute(attribute), value);
}
detach(appended);
flushChanges();
assert.equal(appendedVideo.getAttribute('preload'), 'auto');
assert.equal(appendedVideo.hasAttribute('autoplay'), true);
assert.equal(appendedVideo.getAttribute('loading'), 'eager');
assert.equal(appendedImage.hasAttribute('decoding'), false);
assert.equal(appendedImage.getAttribute('loading'), 'eager');
appendedVideo.setAttribute('src', '/cached.mp4');
assert.equal(changes.length, 0, 'site-retained detached videos must stop delivering attribute records');

const authoredDecoding = new Element('img', {decoding: 'sync'}, photo);
added(authoredDecoding);
assert.equal(authoredDecoding.getAttribute('loading'), 'lazy');
assert.equal(authoredDecoding.getAttribute('decoding'), 'sync');
detach(authoredDecoding);
flushChanges();
assert.equal(authoredDecoding.hasAttribute('loading'), false);
assert.equal(authoredDecoding.getAttribute('decoding'), 'sync');

for (const [name, attributes] of [['article', {}], ['div', {role: 'article'}],
    ['div', {'data-testid': 'cellInnerDiv'}], ['div', {'data-testid': 'post'}], ['main', {}]]) {
    const card = new Element(name, attributes, root);
    const holder = new Element('div', {'data-testid': 'videoPlayer'}, card);
    const clip = makeVideo(holder);
    added(card);
    assert.equal(clip.getAttribute('preload'), 'none');
    assert.equal(clip.paused, true);
    dispatch('click', holder, {isTrusted: true});
    assert.equal(clip.getAttribute('preload'), 'auto');
    detach(card);
    flushChanges();
}
const unrelated = makeVideo(root);
added(unrelated);
assert.equal(unrelated.paused, false);
const url = 'https://video.twimg.com/test/preview.mp4?tag=1';
function preview(src = url) {
    const clip = Object.assign(makeVideo(tweet, src), {
        src, currentSrc: src, paused: true, currentTime: 0, duration: 25,
        played: {length: 0}, buffered: {length: 1}, poster: 'poster', preload: 'none',
        querySelector: () => null,
        getBoundingClientRect: () => ({width: 160, height: 90, top: 1100, bottom: 1190}),
        load() { this.buffered.length = 0; },
    });
    added(clip);
    return clip;
}
const candidate = preview();
for (const src of ['blob:https://x.com/example', url + '&sig=1', 'https://example.org/test.mp4']) {
    assert.ok(!distance.nodes.has(preview(src)));
}
distance.move(candidate, false);
distance.move(candidate, true);
assert.equal(timers.size, 0);
for (const protect of [
    clip => dispatch('seeking', clip),
    clip => dispatch('pointerdown', clip),
    clip => { clip.currentSrc = clip.src = url + '2'; },
    clip => { clip.played.length = 1; },
    clip => { clip.srcObject = {}; },
    clip => { clip.paused = false; },
    clip => { clip.remote = {state: 'connected'}; },
    clip => { document.pictureInPictureElement = clip; },
]) {
    const clip = preview();
    distance.move(clip, false);
    assert.equal(timers.size, 1);
    protect(clip);
    for (const fn of timers.values()) fn();
    assert.equal(clip.buffered.length, 1);
    document.pictureInPictureElement = null;
}
distance.move(candidate, false);
for (const fn of timers.values()) fn();
assert.equal(candidate.buffered.length, 0);
assert.equal(document[Symbol.for('astra.lightweightX')].released, 1);
function streamPlayer(source = new MediaSource()) {
    const holder = new Element('div', {'data-testid': 'videoPlayer'}, tweet);
    const src = urls.createObjectURL(source);
    const v = Object.assign(makeVideo(holder, src), {
        paused: true, played: {length: 0}, querySelector: () => null,
    });
    added(holder);
    return {v, src};
}
for (const source of [{}, Object.assign(new MediaSource(), {readyState: 'open'})]) {
    const {v, src} = streamPlayer(source);
    assert.equal(v.getAttribute('src'), src);
}
const stats = document[Symbol.for('astra.lightweightX')];
for (const origin of ['https://example.org', 'https://x.com.example.org', 'https://x.com']) {
    const holder = new Element('div', {'data-testid': 'videoPlayer'}, tweet);
    const src = 'blob:' + origin + '/preexisting';
    const v = Object.assign(makeVideo(holder, src), {
        paused: true, muted: false, played: {length: 0}, querySelector: () => null,
    });
    added(holder);
    assert.equal(v.hasAttribute('src'), origin !== 'https://x.com');
    urls.revokeObjectURL(src);
}
const held = streamPlayer();
assert.equal(stats.held, 1);
dispatch('click', held.v, {isTrusted: false});
dispatch('pointerdown', held.v);
assert.equal(held.v.hasAttribute('src'), false);
dispatch('keydown', held.v, {key: 'Enter'});
flushChanges();
assert.equal(held.v.getAttribute('src'), held.src);
assert.equal(stats.resumed, 1);
const replaced = streamPlayer();
replaced.v.setAttribute('src', '/replacement.mp4');
flushChanges();
dispatch('click', replaced.v);
assert.equal(replaced.v.getAttribute('src'), '/replacement.mp4');
const revoked = streamPlayer();
urls.revokeObjectURL(revoked.src);
dispatch('click', revoked.v);
assert.equal(revoked.v.hasAttribute('src'), false);
const unmounted = streamPlayer();
detach(unmounted.v);
flushChanges();
assert.equal(unmounted.v.hasAttribute('src'), false);
unmounted.v.setAttribute('muted', '');
assert.equal(changes.length, 0, 'a held stream must stop delivering attribute records while detached');
urls.revokeObjectURL(unmounted.src);

const previewDistance = distance;
stats.setSmart(true);
const smartObserver = distance;
const detachedPlayers = [];
for (let index = 0; index < 193; index++) {
    const entry = streamPlayer();
    assert.equal(entry.v.hasAttribute('src'), false, 'detached players must free tracking slots');
    assert.ok(smartObserver.nodes.has(entry.v));
    detachedPlayers.push({...entry, parent: entry.v.parent});
    detach(entry.v);
    flushChanges();
    assert.ok(!smartObserver.nodes.has(entry.v));
}
const {v: returning, parent: previousParent} = detachedPlayers[0];
returning.parent = previousParent;
previousParent.children.push(returning);
returning.isConnected = true;
added(returning);
assert.ok(smartObserver.nodes.has(returning));
assert.ok(observer.targets.get(returning).attributeFilter.includes('src'));
assert.equal(returning.hasAttribute('src'), false);
assert.equal(stats.held, 1);
// A burst of wheel events should update the deadline without creating 100 timers.
document.hidden = false;
for (const clip of smartObserver.nodes) clip.paused = true;
document.querySelector = () => null;
smartObserver.callback([{target: returning, isIntersecting: true, intersectionRatio: 1,
    boundingClientRect: {width: 160, height: 90}}]);
let quality = {totalVideoFrames: 10, droppedVideoFrames: 1};
returning.getVideoPlaybackQuality = () => quality;
dispatch('playing', returning);
now += 40;
quality = {totalVideoFrames: 14, droppedVideoFrames: 2};
dispatch('timeupdate', returning);
assert.equal(stats.frameStats.startFrames, 4);
assert.equal(stats.frameStats.startDrops, 1);
const dwellSerial = serial;
for (let i = 0; i < 100; i++) {
    now++;
    dispatch('scroll', document);
}
quality = {totalVideoFrames: 20, droppedVideoFrames: 3};
dispatch('timeupdate', returning);
assert.equal(stats.frameStats.scrollFrames, 6);
assert.equal(stats.frameStats.scrollDrops, 1);
assert.equal(serial, dwellSerial);
assert.ok(timers.has(dwellSerial));
const checkDeadline = timers.get(dwellSerial);
timers.delete(dwellSerial);
now += 60;
checkDeadline();
assert.equal(serial, dwellSerial + 1);
assert.equal(returning.hasAttribute('src'), false);
document.hidden = true;
detach(returning);
flushChanges();
stats.setSmart(false);
distance = previewDistance;

const remaining = streamPlayer();
assert.equal(stats.held, 1);
distance.move(preview(), false);
dispatch('pagehide', document);
assert.equal(remaining.v.getAttribute('src'), remaining.src);
assert.equal(returning.getAttribute('src'), detachedPlayers[0].src);
assert.equal(urls.createObjectURL, createObjectURL);
assert.equal(urls.revokeObjectURL, revokeObjectURL);
assert.equal(timers.size, 0);
assert.equal(distance.nodes.size, 0);
assert.equal(document[Symbol.for('astra.lightweightX')], undefined);
assert.equal(video.getAttribute('preload'), 'metadata');
assert.equal(video.hasAttribute('autoplay'), true);
assert.equal(video.hasAttribute('loading'), false);
assert.ok(images.every(image => !image.hasAttribute('loading')));
assert.ok(images.every(image => !image.hasAttribute('decoding')));
video.paused = false;
dispatch('play', video);
assert.equal(video.paused, false);
console.log('X media checks passed');
