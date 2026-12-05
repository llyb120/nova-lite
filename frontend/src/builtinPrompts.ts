/**
 * Nova 内置「通用指令」的提示词模板。
 */

/**
 * 展开 `/plan <目标>`：在 Build 模式下静默注入「先出计划、少追问」指令。
 */
export function buildPlanPrompt(goal: string): string {
  return `请针对以下目标给出完整实施计划。直接规划并写出可执行步骤，不要先就方案细节反复追问澄清；有不确定处请在计划中写明假设后继续。

目标：
${goal}`;
}

/**
 * 展开 `/easy <目标>`：用于目标明确、改法直接的小改动。
 */
export function buildEasyPrompt(goal: string): string {
  return `请以“快速小改动”方式完成下面的任务。这个任务应当是目标明确、影响范围有限、修改方式显而易见的改动；保持改动聚焦，不要借机重构或扩大范围。

执行要求：
- 先读取完成任务所必需的直接相关代码和上下文，然后直接实施最小、清晰的修改；不要为显而易见的细节反复追问或展开复杂方案讨论。
- 不要做复杂的验证或全面回归：修改后只保留项目已有的最低成本编译 / 类型检查（或等价的基本构建校验）。
- 不要运行任何测试，也不要新增、修改或专门编写测试；不要运行 lint、集成测试、端到端测试、性能检查或其他额外验证。这里的“基本编译 / 类型检查”是唯一例外。
- 仍须保证基本的语法、类型和明显的逻辑正确性，检查最终 diff；不要为了省步骤而忽略会直接暴露编译错误的基本检查。
- 如果你发现任务实际上并不简单、需求存在阻塞性不确定，或基本检查之外必须进行复杂验证才能安全修改，请停止扩大执行范围，说明原因并向我确认，不要擅自把复杂任务当作快速小改动完成。

完成后用简短文字说明改了什么，以及执行的基本编译 / 类型检查结果；若未执行检查，说明原因。

任务：
${goal}`;
}

/**
 * 展开 `/setup <目标>`：指导 agent 把一个模型 / provider 接入 Lyra。
 */
export function buildIntegrateModelPrompt(goal: string): string {
  return `请把模型「${goal}」接入 Lyra。

## 目标配置文件
~/.nova-lite/alkaid/config.jsonc —— OpenCode 风格的 JSONC，允许注释与尾逗号（加载器会自动剥离）。

## 配置结构
\`\`\`jsonc
{
  "model": "<providerId>/<modelId>",
  "provider": {
    "<providerId>": {
      "npm": "@ai-sdk/openai-compatible",
      "options": { "baseURL": "https://.../v1", "apiKey": "sk-..." },
      "models": {
        "<modelId>": { "reasoning": true, "limit": { "context": 131072, "output": 8192 } }
      }
    }
  }
}
\`\`\`

## 步骤
1. 先读取现有配置；不存在则新建为 \`{ "provider": {} }\`。
2. 确定「${goal}」的接入信息：baseURL、精确模型 id、是否推理模型、上下文/输出窗口、API key。
3. 在 provider 下新增或更新一个 provider 块；如需设为默认，把顶层 model 更新为 \`<providerId>/<modelId>\`。
4. 完成后告诉我：本次 /setup 轮次结束后 Nova Lite 会自动重载 Lyra 配置并刷新模型列表。`;
}
