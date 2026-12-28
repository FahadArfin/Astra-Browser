const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '../crates/app/src/segments/seek.js'), 'utf8');
const id = 'dQx12345678';
const location = { origin: 'https://www.youtube.com', pathname: '/watch', search: `?v=${id}` };
const window = {};
window.top = window;

class HTMLVideoElement {}
let ranges = [[0, 60]];
const video = Object.assign(new HTMLVideoElement(), {
    readyState: 1,
    duration: 60,
    currentTime: 12.125,
    seekable: {
        get length() { return ranges.length; },
        start: index => ranges[index][0],
        end: index => ranges[index][1],
    },
});
let showingAd = false;
const player = {
    closest: () => null,
    querySelector: () => video,
    matches: () => showingAd,
    getVideoData: () => ({ video_id: id }),
};
const document = { querySelector: () => player };
const seek = vm.runInNewContext(source, { window, document, location, URLSearchParams, HTMLVideoElement });

const skip = seek(id, 'watch', true, [[10, 16, 60], [12, 20, 60]], null);
assert.equal(skip.result, 'jumped');
assert.equal(skip.row, 1);
assert.equal(video.currentTime, 20);
assert.equal(skip.undo.position, 12.125);
assert.equal(skip.undo.duration, 60);

const restore = () => seek(id, 'watch', false, [], skip.undo).result;
showingAd = true;
assert.equal(restore(), 'unavailable');
showingAd = false;
video.mediaKeys = {};
assert.equal(restore(), 'unavailable');
video.mediaKeys = null;
ranges = [[16, 60]];
assert.equal(restore(), 'unavailable');
ranges = [[0, 60]];
video.duration = 55;
assert.equal(restore(), 'timing_mismatch');
video.duration = 60;
location.search = '?v=xxxxxxxxxxx';
assert.equal(restore(), 'page_changed');
assert.equal(video.currentTime, 20);
location.search = `?v=${id}`;
assert.equal(restore(), 'restored');
assert.equal(video.currentTime, 12.125);

const selected = seek(id, 'watch', false, [[25, 30, 60]], null);
assert.equal(selected.result, 'jumped');
assert.equal(selected.row, null);
assert.equal(selected.undo.position, 12.125);
assert.equal(video.currentTime, 30);
assert.equal(seek(id, 'watch', false, [[25, 30, 60]], null).result, 'already_there');
