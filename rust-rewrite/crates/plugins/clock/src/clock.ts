// The clock plugin's own pi extension: one tool written in TypeScript, registered here rather
// than bridged to the service.
//
// The settings arrive as environment variables fixed at session start (D14): the service
// resolves them before `docker run`, so this file reads one JSON object once and never asks.

export default function (pi: any) {
  let format = "iso";
  try {
    const settings = JSON.parse(process.env.ICARUS_PLUGIN_CLOCK_SETTINGS || "{}");
    if (typeof settings.format === "string") format = settings.format;
  } catch {
    // A broken value means the declared default: the clock still answers.
  }

  pi.registerTool({
    name: "clock_now",
    label: "Clock",
    description: "The exact current date and time; call it when the current time or date matters for the answer",
    parameters: { type: "object", properties: {}, additionalProperties: false },
    async execute() {
      const now = new Date();
      const text =
        format === "short"
          ? now.toISOString().slice(0, 16).replace("T", " ") + " UTC"
          : now.toISOString();
      return { content: [{ type: "text", text }] };
    },
  });
}
