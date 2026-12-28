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

const jumpStart = () => seek(id, 'watch', false, [[25, 30, 60]], null, false, true);
ranges = [[27, 60]];
assert.equal(jumpStart().result, 'unavailable');
assert.equal(video.currentTime, 30);
ranges = [[0, 60]];
const start = jumpStart();
assert.equal(start.result, 'jumped');
assert.equal(start.row, null);
assert.equal(video.currentTime, 25);
assert.equal(jumpStart().result, 'already_there');
assert.equal(seek(id, 'watch', false, [], start.undo).result, 'restored');
assert.equal(video.currentTime, 30);

// The native automatic request keeps the approved row numbers and omits
// timings for unchecked categories.
const auto = () => seek(id, 'watch', true, [null, [12, 20, 60], [35, 40, 60]], null, true);
video.currentTime = 12.125;
for (const flag of ['paused', 'seeking', 'ended']) {
    video[flag] = true;
    assert.equal(auto().result, 'unavailable');
    assert.equal(video.currentTime, 12.125);
    video[flag] = false;
}
showingAd = true;
assert.equal(auto().result, 'unavailable');
showingAd = false;
video.mediaKeys = {};
assert.equal(auto().result, 'unavailable');
video.mediaKeys = null;
location.search = '?v=xxxxxxxxxxx';
assert.equal(auto().result, 'page_changed');
location.search = `?v=${id}`;
ranges = [[18, 60]];
assert.equal(auto().result, 'unavailable');
ranges = [[0, 60]];
assert.equal(video.currentTime, 12.125);

const automaticSkip = auto();
assert.equal(automaticSkip.result, 'jumped');
assert.equal(automaticSkip.row, 1);
assert.equal(automaticSkip.undo.position, 12.125);
assert.equal(video.currentTime, 20);
assert.equal(auto().result, 'outside_segment');
assert.equal(seek(id, 'watch', false, [], automaticSkip.undo).result, 'restored');
assert.equal(video.currentTime, 12.125);

video.paused = true;
assert.equal(seek(id, 'watch', true, [[12, 20, 60]], null).result, 'jumped');
assert.equal(video.currentTime, 20);

video.paused = false;
video.currentTime = 12.125;
const connected = [[10, 16, 60], [12, 20, null], null, [20, 25, 0], [25.5, 30, 60]];
const combined = seek(id, 'watch', true, connected, null, true);
assert.equal(combined.result, 'jumped');
assert.equal(combined.row, 3);
assert.equal(video.currentTime, 25);
assert.equal(combined.undo.position, 12.125);
assert.equal(seek(id, 'watch', false, [], combined.undo).result, 'restored');
assert.equal(video.currentTime, 12.125);

const manualCurrent = seek(id, 'watch', true, connected, null);
assert.equal(manualCurrent.row, 1);
assert.equal(video.currentTime, 20);

video.currentTime = 12.125;
const mismatchedBridge = [[10, 16, 60], [15, 20, 50], [20, 25, 60]];
assert.equal(seek(id, 'watch', true, mismatchedBridge, null, true).row, 0);
assert.equal(video.currentTime, 16);

video.currentTime = 12.125;
ranges = [[0, 16], [19, 60]];
const acrossGap = [[10, 16, 60], [15, 20, 60]];
assert.equal(seek(id, 'watch', true, acrossGap, null, true).row, 0);
assert.equal(video.currentTime, 16);
