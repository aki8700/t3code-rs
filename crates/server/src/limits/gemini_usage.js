// Read the account's quota page in a separate tab from any active conversation.
const task = await taskSpace("T3 Gemini usage limits");
try {
  const page = await task.newPage();
  await page.goto("https://gemini.google.com/usage?hl=ja", { timeout: 8000 });
  await page.waitForFunction(() => [...document.querySelectorAll("li strong")]
    .some(el => /[%％]\s*使用中/.test(el.innerText)), undefined, { timeout: 6500 });
  const readings = await page.evaluate(() => {
    if (location.origin !== "https://gemini.google.com" || !location.pathname.endsWith("/usage")) return [];
    const rows = [];
    for (const item of document.querySelectorAll("li")) {
      const text = item.innerText;
      const weekly = /1\s*週間の上限/.test(text);
      if (!weekly && !text.includes("現在の使用量")) continue;
      const percent = text.match(/(\d+(?:\.\d+)?)\s*[%％]\s*使用中/);
      if (!percent) continue;
      const now = new Date();
      const clock = text.match(/(?:(\d{1,2})月(\d{1,2})日(?:の)?)?(\d{1,2}):(\d{2})\s*にリセット/);
      let reset = null;
      if (clock && (!!clock[1] || !weekly)) {
        const date = new Date(now);
        if (clock[1]) date.setMonth(Number(clock[1]) - 1, Number(clock[2]));
        date.setHours(Number(clock[3]), Number(clock[4]), 0, 0);
        if (date.getTime() + 60000 <= now.getTime()) {
          if (clock[1]) date.setFullYear(date.getFullYear() + 1);
          else date.setDate(date.getDate() + 1);
        }
        const minutes = (date - now) / 60000;
        if (minutes >= -1 && minutes <= (weekly ? 7 * 1440 + 60 : 301)) reset = date.toISOString();
      }
      rows.push({ weekly, used: Number(percent[1]), reset });
    }
    return rows;
  });
  console.log("T3_GEMINI_QUOTA=" + JSON.stringify(readings));
} finally {
  await task.finish({ keep: [] });
}
