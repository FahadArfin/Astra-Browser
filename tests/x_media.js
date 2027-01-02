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
    closest(selector) {
        const matches = selector.split(', ').some(part => {
            const match = /^(\w+)?(?:\[([^=]+)="([^"]+)"\])?$/.exec(part);
            assert.ok(match, part);
            const [, tag, name, value] = match;
            return (!tag || this.localName === tag) && (!name || this.getAttribute(name) === value);
        });
        return matches ? this : this.parent?.closest(selector) ?? null;
    }
    *descendants() {
        for (const child of this.children) {
            yield child;
            yield* child.descendants();
        }
    }
    querySelectorAll(tag) { return [...this.descendants()].filter(node => node.localName === tag); }
    getAttribute(name) { return this.attributes.get(name) ?? null; }
    hasAttribute(name) { return this.attributes.has(name); }
    setAttribute(name, value) { this.attributes.set(name, value); this.mutated(name); }
    removeAttribute(name) { if (this.attributes.delete(name)) this.mutated(name); }
    mutated(name) {
        if (observer?.options?.attributeFilter.includes(name)) changes.push({type: 'attributes', target: this});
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
    observe(_, options) { this.options = options; }
    disconnect() { this.options = null; }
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
const dialog = new Element('div', {role: 'dialog'}, tweet);
const viewer = makeVideo(dialog);
const document = {documentElement: root, hidden: true, addEventListener, createTreeWalker(node) {
    const descendants = node.descendants();
    return {nextNode: () => descendants.next().value};
}};
let now = 0;
vm.runInNewContext(fs.readFileSync(path.join(__dirname, '../crates/engine/src/lightweight_x.js'), 'utf8'), {
    document, window: {addEventListener}, Element, MutationObserver, AbortController,
    performance: {now: () => now}, Node: {ELEMENT_NODE: 1}, NodeFilter: {SHOW_ELEMENT: 1},
});
flushChanges();

assert.equal(video.paused, true);
assert.equal(video.getAttribute('preload'), 'none');
assert.equal(video.hasAttribute('autoplay'), false);
assert.equal(video.getAttribute('src'), '/clip.mp4');
assert.equal(viewer.paused, false);
assert.equal(images[0].hasAttribute('loading'), false);
assert.equal(images[1].getAttribute('loading'), 'lazy');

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

dispatch('pagehide', document);
assert.equal(document[Symbol.for('astra.lightweightX')], undefined);
assert.equal(video.getAttribute('preload'), 'metadata');
assert.equal(video.hasAttribute('autoplay'), true);
assert.ok(images.every(image => !image.hasAttribute('loading')));
video.paused = false;
dispatch('play', video);
assert.equal(video.paused, false);
console.log('X media checks passed');
