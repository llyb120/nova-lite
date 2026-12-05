import { defaultWorkspaceLayout, setWorkspaceLayout, workspaceLayout } from "../workspaceLayout";

export default function AppearanceLayoutSettings() {
  return (
    <section class="settings-group">
      <h3 class="settings-group-title">文件侧栏</h3>
      <p class="settings-group-desc">
        即时生效；开合按会话记住，其余全局记住。拖动侧栏边缘也会更新比例；选区颜色跟随明暗主题。
      </p>
      <div class="appearance-toggles">
        <label class="backend-switch appearance-switch-row">
          <input
            type="checkbox"
            checked={workspaceLayout.open}
            onChange={(e) => setWorkspaceLayout({ open: e.currentTarget.checked })}
          />
          <span>在当前会话显示文件侧栏</span>
        </label>
        <label class="backend-switch appearance-switch-row">
          <input
            type="checkbox"
            checked={workspaceLayout.softWrap}
            onChange={(e) => setWorkspaceLayout({ softWrap: e.currentTarget.checked })}
          />
          <span>代码软换行</span>
        </label>
        <label class="backend-switch appearance-switch-row">
          <input
            type="checkbox"
            checked={workspaceLayout.minimap}
            onChange={(e) => setWorkspaceLayout({ minimap: e.currentTarget.checked })}
          />
          <span>超过一屏时显示代码缩略图</span>
        </label>
      </div>
      <div class="field appearance-slider-field">
        <div class="appearance-slider-head">
          <span class="field-label">侧栏宽度</span>
          <span class="appearance-slider-val">
            {workspaceLayout.widthRatio === null
              ? "自动（默认 480 px）"
              : `${Math.round(workspaceLayout.widthRatio * 100)}%`}
          </span>
        </div>
        <input
          class="appearance-range"
          aria-label="侧栏宽度比例"
          type="range"
          min="20"
          max="70"
          step="1"
          value={(workspaceLayout.widthRatio ?? 0.4) * 100}
          onInput={(e) => setWorkspaceLayout({ widthRatio: Number(e.currentTarget.value) / 100 })}
        />
      </div>
      <div class="appearance-reset-row">
        <button
          type="button"
          class="btn secondary small"
          onClick={() => setWorkspaceLayout(defaultWorkspaceLayout)}
        >
          重置侧栏布局
        </button>
      </div>
    </section>
  );
}
