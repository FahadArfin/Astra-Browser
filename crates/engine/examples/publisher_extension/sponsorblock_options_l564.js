function (expectedUrl, operation) {
    if (location.href !== expectedUrl || document.readyState !== "complete") return false;

    // Only the published Sponsor category control and its corresponding
    // stored enum are inspected. The extension owns its normal change handler.
    const select = document.querySelector("#behavior:not(.hidden) #sponsorSkipOption select");
    if (!select || select.disabled) return false;
    const state = window.__astraSponsorBlockOptionsL564;

    switch (operation) {
        case "select-manual":
            if (state || select.value !== "autoSkip"
                || !Array.from(select.options).some(option => option.value === "manualSkip")) {
                return false;
            }
            window.__astraSponsorBlockOptionsL564 = { checking: false, saved: false };
            select.value = "manualSkip";
            select.dispatchEvent(new Event("change", { bubbles: true }));
            return true;
        case "saved":
            if (!state || select.value !== "manualSkip" || !chrome.storage?.sync) return false;
            if (!state.checking && !state.saved) {
                state.checking = true;
                chrome.storage.sync.get("categorySelections", result => {
                    // SponsorBlock 6.1.7 stores CategorySkipOption.ManualSkip as 1.
                    const categorySelections = result?.categorySelections;
                    state.saved = !chrome.runtime.lastError && Array.isArray(categorySelections)
                        && categorySelections.some(row => row.name === "sponsor" && row.option === 1);
                    state.checking = false;
                });
            }
            return state.saved;
        case "restored":
            return !state && select.value === "manualSkip";
        default:
            return false;
    }
}
