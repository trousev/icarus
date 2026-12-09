// A collapsible section heading in the sidebar: "Pinned", a folder, "Users", "Groups".

import { ChevronRightIcon } from './Icons';

export function SectionHeader({
  label,
  collapsed,
  onToggle,
  dropActive = false,
}: {
  label: string;
  collapsed: boolean;
  onToggle: () => void;
  dropActive?: boolean;
}) {
  return (
    <button
      className={`chat-group-label section-toggle${collapsed ? ' collapsed' : ''}${
        dropActive ? ' drop-target' : ''
      }`}
      type="button"
      aria-expanded={!collapsed}
      onClick={onToggle}
    >
      <span className="section-chevron" aria-hidden="true">
        <ChevronRightIcon />
      </span>
      <span className="section-name">{label}</span>
    </button>
  );
}
