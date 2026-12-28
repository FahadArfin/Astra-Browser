const video = document.querySelector("video");
const config = await fetch("/media.json").then(requireResponse).then(response => response.json());
const keySystem = "org.w3.clearkey";
let stage = "configuration";

function requireResponse(response) {
    if (!response.ok) throw new Error(`Fixture HTTP ${response.status}`);
    return response;
}

function once(target, name) {
    return new Promise(resolve => target.addEventListener(name, resolve, {once: true}));
}

function post(event, data = {}) {
    return fetch("/report", {
        method: "POST",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify({event, ...data}),
    }).then(requireResponse);
}

function frameSnapshot() {
    const quality = video.getVideoPlaybackQuality();
    return {
        time: video.currentTime,
        total: quality.totalVideoFrames,
        dropped: quality.droppedVideoFrames,
    };
}

function encodeKeyId(buffer) {
    return btoa(String.fromCharCode(...new Uint8Array(buffer)))
        .replace(/=+$/, "").replaceAll("+", "-").replaceAll("/", "_");
}

async function playEncrypted() {
    if (!isSecureContext || !MediaSource.isTypeSupported(config.mime) ||
        typeof video.requestVideoFrameCallback !== "function") {
        throw new Error("Secure H.264 MediaSource playback and video frame callbacks are required");
    }
    const access = await navigator.requestMediaKeySystemAccess(keySystem, [{
        initDataTypes: ["cenc"],
        videoCapabilities: [{contentType: config.mime, encryptionScheme: "cenc"}],
        distinctiveIdentifier: "not-allowed",
        persistentState: "not-allowed",
        sessionTypes: ["temporary"],
    }]);
    const selected = access.getConfiguration();
    if (access.keySystem !== keySystem || selected.distinctiveIdentifier !== "not-allowed" ||
        selected.persistentState !== "not-allowed" ||
        selected.sessionTypes.join() !== "temporary" || selected.initDataTypes.join() !== "cenc" ||
        selected.videoCapabilities.length !== 1 ||
        selected.videoCapabilities[0].contentType !== config.mime ||
        selected.videoCapabilities[0].encryptionScheme !== "cenc") {
        throw new Error("WebView2 selected an unexpected Clear Key configuration");
    }
    const keys = await access.createMediaKeys();
    await video.setMediaKeys(keys);
    const session = keys.createSession("temporary");
    const source = new MediaSource();
    const sourceUrl = URL.createObjectURL(source);
    let openedSession = false;
    let callbackId;
    try {
        stage = "append-cenc-media";
        const encrypted = once(video, "encrypted");
        const waitingForKey = once(video, "waitingforkey");
        const open = once(source, "sourceopen");
        video.src = sourceUrl;
        await open;
        const buffer = source.addSourceBuffer(config.mime);
        for (const path of config.resources) {
            const bytes = await fetch(path).then(requireResponse).then(response => response.arrayBuffer());
            const updated = once(buffer, "updateend");
            buffer.appendBuffer(bytes);
            await updated;
        }
        source.endOfStream();

        stage = "cenc-init-data";
        const init = await encrypted;
        if (init.initDataType !== "cenc" || !init.initData?.byteLength) {
            throw new Error("The encrypted MP4 did not provide CENC initialization data");
        }
        const licenseMessage = once(session, "message");
        await session.generateRequest(init.initDataType, init.initData);
        openedSession = true;
        const message = await licenseMessage;
        if (message.messageType !== "license-request") throw new Error("Expected a license request");

        let count = 0;
        let first;
        const frames = new Promise(resolve => {
            function presented(_now, frame) {
                const current = {
                    time: frame.mediaTime,
                    presented: frame.presentedFrames,
                    dimensions: [frame.width, frame.height],
                };
                first ??= current;
                count += 1;
                // Presentation timestamps can lead the media clock by one frame.
                // Observe both clocks before sending the licensed playback sample.
                if (count >= 24 && current.time - first.time >= 1 && video.currentTime >= 1) {
                    resolve({count, first, last: current});
                }
                else callbackId = video.requestVideoFrameCallback(presented);
            }
            callbackId = video.requestVideoFrameCallback(presented);
        });

        stage = "waiting-for-license";
        const playing = video.play();
        const playFailure = new Promise((_, reject) => { playing.catch(reject); });
        await Promise.race([waitingForKey, playFailure]);
        const before = frameSnapshot();
        const start = performance.now();
        await new Promise(resolve => setTimeout(resolve, 750));
        const after = frameSnapshot();
        const elapsedMs = performance.now() - start;
        if (count !== 0 || before.total !== 0 || after.total !== 0 ||
            before.time >= 0.1 || after.time >= 0.1) {
            throw new Error("The video advanced while the license was withheld");
        }
        await post("waiting", {before, after, count, elapsedMs, initDataType: init.initDataType,
            requestType: message.messageType, userAgent: navigator.userAgent});

        stage = "license-exchange";
        const response = await fetch("/license", {
            method: "POST", headers: {"Content-Type": "application/json"}, body: message.message,
        }).then(requireResponse);
        const statusChanged = once(session, "keystatuseschange");
        await session.update(await response.arrayBuffer());
        if (session.keyStatuses.size === 0) await statusChanged;
        const statuses = Array.from(session.keyStatuses, ([id, status]) => [encodeKeyId(id), status]);
        if (statuses.length !== 1 || statuses[0][0] !== config.kid || statuses[0][1] !== "usable") {
            throw new Error("WebView2 did not report the fixture key as usable");
        }

        stage = "encrypted-frame-progression";
        await playing;
        const presentation = await frames;
        await post("playing", {
            keySystem: access.keySystem, scheme: selected.videoCapabilities[0].encryptionScheme,
            keyStatus: statuses[0][1], sessionType: selected.sessionTypes[0],
            visible: document.visibilityState === "visible", playing: !video.paused && !video.ended,
            presentation, quality: frameSnapshot(),
        });
        stage = "native-statistics";
        await fetch("/finish").then(requireResponse);
    } finally {
        if (callbackId !== undefined) video.cancelVideoFrameCallback(callbackId);
        video.pause();
        video.removeAttribute("src");
        video.load();
        URL.revokeObjectURL(sourceUrl);
        if (openedSession) {
            await session.close();
            await session.closed;
        }
        await video.setMediaKeys(null);
    }
    await post("closed");
}

const mediaError = once(video, "error").then(() => {
    throw new Error(`Media element error ${video.error?.code}: ${video.error?.message}`);
});
try {
    await Promise.race([playEncrypted(), mediaError]);
} catch (error) {
    await post("error", {stage, name: error.name, message: error.message});
}
