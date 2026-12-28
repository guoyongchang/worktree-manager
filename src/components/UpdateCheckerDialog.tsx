import { type FC, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
} from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from '@/components/ui/tooltip';
import {
  Rocket,
  CheckCircle,
  AlertTriangle,
  Loader2,
  ArrowRight,
  Globe,
  Github,
  Zap,
  Plus,
  Gauge,
  ChevronDown,
  ChevronUp,
} from 'lucide-react';
import type { UpdateInfo, ChannelStatus, MirrorTestResult, MirrorSource } from '@/hooks/useUpdater';
import { isValidMirrorUrl, validateMirrorUrl } from '@/utils/updater';

// --- Simple Markdown Renderer (reused from UpdaterDialogs) ---

const SimpleMarkdown: FC<{ content: string }> = ({ content }) => {
  const lines = content.split('\n');
  const elements: React.ReactNode[] = [];
  let listItems: string[] = [];
  let key = 0;

  const flushList = () => {
    if (listItems.length > 0) {
      elements.push(
        <ul key={key++} className="space-y-1 mb-2">
          {listItems.map((item, i) => (
            <li key={i} className="text-xs text-[var(--color-text-secondary)] flex items-start gap-1.5">
              <span className="text-[var(--color-accent)] mt-0.5 shrink-0">•</span>
              <span>{renderInline(item)}</span>
            </li>
          ))}
        </ul>
      );
      listItems = [];
    }
  };

  const renderInline = (text: string): React.ReactNode => {
    const parts: React.ReactNode[] = [];
    let remaining = text;
    let partKey = 0;
    while (remaining.length > 0) {
      const boldMatch = remaining.match(/\*\*(.+?)\*\*/);
      const codeMatch = remaining.match(/`(.+?)`/);
      const boldIdx = boldMatch?.index ?? Infinity;
      const codeIdx = codeMatch?.index ?? Infinity;
      if (boldIdx === Infinity && codeIdx === Infinity) { parts.push(remaining); break; }
      if (boldIdx <= codeIdx && boldMatch) {
        parts.push(remaining.slice(0, boldIdx));
        parts.push(<strong key={partKey++} className="text-[var(--color-text-primary)] font-medium">{boldMatch[1]}</strong>);
        remaining = remaining.slice(boldIdx + boldMatch[0].length);
      } else if (codeMatch) {
        parts.push(remaining.slice(0, codeIdx));
        parts.push(<code key={partKey++} className="px-1 py-0.5 bg-[var(--color-bg-elevated)] rounded text-[10px] text-[var(--color-accent)]">{codeMatch[1]}</code>);
        remaining = remaining.slice(codeIdx + codeMatch[0].length);
      }
    }
    return parts.length === 1 ? parts[0] : <>{parts}</>;
  };

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) { flushList(); continue; }
    const headingMatch = trimmed.match(/^(#{1,3})\s+(.+)$/);
    if (headingMatch) {
      flushList();
      elements.push(
        <h4 key={key++} className="text-xs font-semibold text-[var(--color-text-primary)] mb-1 mt-2 first:mt-0">
          {renderInline(headingMatch[2])}
        </h4>
      );
      continue;
    }
    const listMatch = trimmed.match(/^[-*]\s+(.+)$/);
    if (listMatch) { listItems.push(listMatch[1]); continue; }
    flushList();
    elements.push(
      <p key={key++} className="text-xs text-[var(--color-text-secondary)] mb-1">
        {renderInline(trimmed)}
      </p>
    );
  }
  flushList();
  return <div className="select-text">{elements}</div>;
};

// --- Channel Card ---

interface ChannelCardProps {
  title: string;
  subtitle: string;
  icon: React.ReactNode;
  status: ChannelStatus;
  version?: string | null;
  error?: string;
  buttonLabel: string;
  onAction: () => void;
  accentColor: string; // e.g. 'blue' or 'emerald'
}

const ChannelCard: FC<ChannelCardProps> = ({
  title,
  subtitle,
  icon,
  status,
  version,
  error,
  buttonLabel,
  onAction,
  accentColor,
}) => {
  const { t } = useTranslation();

  const accentClasses: Record<string, { bg: string; border: string; btn: string; text: string }> = {
    blue: {
      bg: 'bg-[var(--color-accent)]/5',
      border: 'border-[var(--color-accent)]/20',
      btn: 'bg-[var(--color-accent)] hover:bg-[var(--color-accent-hover)] text-[var(--color-accent-fg)]',
      text: 'text-[var(--color-accent)]',
    },
    emerald: {
      bg: 'bg-emerald-500/5',
      border: 'border-emerald-500/20',
      btn: 'bg-emerald-600 hover:bg-emerald-500 text-white',
      text: 'text-[var(--color-success)]',
    },
  };
  const accent = accentClasses[accentColor] ?? accentClasses.blue;

  return (
    <div className={`flex-1 rounded-lg border ${accent.border} ${accent.bg} p-4 flex flex-col min-w-0`}>
      {/* Header */}
      <div className="flex items-center gap-2.5 mb-1">
        <div className={`w-8 h-8 rounded-md ${accent.bg} border ${accent.border} flex items-center justify-center`}>
          {icon}
        </div>
        <div className="min-w-0">
          <h3 className="text-sm font-semibold text-[var(--color-text-primary)] truncate">{title}</h3>
          <p className="text-[11px] text-[var(--color-text-muted)] truncate">{subtitle}</p>
        </div>
      </div>

      {/* Content */}
      <div className="flex-1 flex flex-col items-center justify-center py-5">
        {status === 'idle' || status === 'checking' ? (
          <div className="flex flex-col items-center gap-2">
            <Loader2 className={`w-7 h-7 ${accent.text} animate-spin`} />
            <span className="text-xs text-[var(--color-text-secondary)]">{t('updater.checking')}</span>
          </div>
        ) : status === 'available' ? (
          <div className="flex flex-col items-center gap-2">
            <div className="w-10 h-10 rounded-full bg-[var(--color-accent)]/10 flex items-center justify-center">
              <Rocket className={`w-5 h-5 ${accent.text}`} />
            </div>
            <span className="text-sm font-medium text-[var(--color-text-primary)]">
              v{version}
            </span>
            <span className="text-[11px] text-[var(--color-text-muted)]">{t('updater.newVersionAvailable')}</span>
          </div>
        ) : status === 'up-to-date' ? (
          <div className="flex flex-col items-center gap-2">
            <div className="w-10 h-10 rounded-full bg-green-500/10 flex items-center justify-center">
              <CheckCircle className="w-5 h-5 text-[var(--color-success)]" />
            </div>
            <span className="text-xs text-[var(--color-text-secondary)]">{t('updater.upToDate')}</span>
          </div>
        ) : (
          <div className="flex flex-col items-center gap-2">
            <div className="w-10 h-10 rounded-full bg-orange-500/10 flex items-center justify-center">
              <AlertTriangle className="w-5 h-5 text-orange-400" />
            </div>
            <span className="text-xs text-orange-400 text-center max-w-full break-words line-clamp-2">
              {error || t('updater.checkFailed')}
            </span>
          </div>
        )}
      </div>

      {/* Action button */}
      {status === 'available' && (
        <Button
          className={`w-full ${accent.btn} group`}
          onClick={onAction}
          size="sm"
        >
          {buttonLabel}
          <ArrowRight className="w-3.5 h-3.5 group-hover:translate-x-0.5 transition-transform" />
        </Button>
      )}
    </div>
  );
};

// --- Mirror List Panel ---

interface MirrorListPanelProps {
  results: MirrorTestResult[];
  selectedMirror: MirrorSource | null;
  speedTesting: boolean;
  onTestSpeed: () => void;
  onAddCustomMirror: (name: string, url: string) => Promise<void>;
  onRemoveCustomMirror: (name: string) => Promise<void>;
  onSelectMirror: (mirror: MirrorSource) => Promise<void>;
  onSpeedTestSingle: (mirrorUrl: string) => Promise<void>;
}

const MirrorListPanel: FC<MirrorListPanelProps> = ({
  results,
  selectedMirror,
  speedTesting,
  onTestSpeed,
  onAddCustomMirror,
  // onRemoveCustomMirror is available via props for future per-mirror delete buttons
  onSelectMirror,
  onSpeedTestSingle,
}) => {
  const { t } = useTranslation();
  const [expanded, setExpanded] = useState(false);
  const [newName, setNewName] = useState('');
  const [newUrl, setNewUrl] = useState('');
  const [mirrorUrlError, setMirrorUrlError] = useState<string | null>(null);
  const [testingMirrors, setTestingMirrors] = useState<Set<string>>(new Set());

  const handleAdd = async () => {
    const name = newName.trim();
    const validation = validateMirrorUrl(newUrl);
    if (!name || !newUrl.trim()) return;
    if (!validation.valid) {
      setMirrorUrlError(validation.error);
      return;
    }
    setMirrorUrlError(null);
    try {
      await onAddCustomMirror(name, validation.normalizedUrl);
      setNewName('');
      setNewUrl('');
      onTestSpeed();
    } catch (err) {
      setMirrorUrlError(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <div className="mt-2">
      <button
        type="button"
        className="w-full flex items-center justify-between text-[11px] text-[var(--color-text-secondary)] hover:text-[var(--color-text-secondary)] transition-colors py-1"
        onClick={() => setExpanded(!expanded)}
      >
        <span className="flex items-center gap-1.5">
          <Zap className="w-3 h-3 text-[var(--color-success)]" />
          {speedTesting
            ? t('updater.speedTesting')
            : selectedMirror
              ? t('updater.bestMirror', {
                  name: selectedMirror.name,
                  speed: results.find((r) => r.url === selectedMirror.url)?.speed_mbps ?? '?',
                })
              : t('updater.mirrorList')}
        </span>
        {expanded ? <ChevronUp className="w-3 h-3" /> : <ChevronDown className="w-3 h-3" />}
      </button>

      {expanded && (
        <div className="mt-1 rounded-lg bg-[var(--color-bg-surface)] border border-[var(--color-border)]/50 p-2 space-y-1">
          {results.map((r) => {
            const selectable = r.available && isValidMirrorUrl(r.url);
            return (
              <div
                key={r.name}
                role={selectable ? 'button' : undefined}
                tabIndex={selectable ? 0 : undefined}
                className={`flex items-center justify-between text-[11px] px-2 py-1 rounded ${
                  selectedMirror?.url === r.url
                    ? 'bg-emerald-500/10 border border-emerald-500/20'
                    : selectable ? 'hover:bg-[var(--color-bg-elevated)]/50 cursor-pointer' : 'opacity-60'
                }`}
                onClick={() => selectable && onSelectMirror({ name: r.name, url: r.url, builtin: true })}
              >
                <span className="flex items-center gap-2 min-w-0">
                  <span className={`w-1.5 h-1.5 rounded-full ${selectable ? 'bg-[var(--color-success)]' : 'bg-[var(--color-error)]'}`} />
                  <span className="text-[var(--color-text-secondary)] truncate">{r.name}</span>
                </span>
                <span className="flex items-center gap-2 shrink-0">
                  {selectable ? (
                    <>
                      {r.speed_mbps > 0 ? (
                        <span className="text-[var(--color-success)]">{r.speed_mbps} MB/s</span>
                      ) : (
                        <span className="text-[var(--color-text-muted)]">{r.ping_ms}ms</span>
                      )}
                      {testingMirrors.has(r.url) ? (
                        <Loader2 className="w-3 h-3 text-[var(--color-success)] animate-spin" />
                      ) : (
                        <TooltipProvider delayDuration={300}>
                          <Tooltip>
                            <TooltipTrigger asChild>
                              <button
                                type="button"
                                className="text-[var(--color-text-muted)] hover:text-[var(--color-success)] transition-colors"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  setTestingMirrors((prev) => new Set(prev).add(r.url));
                                  onSpeedTestSingle(r.url).finally(() =>
                                    setTestingMirrors((prev) => {
                                      const next = new Set(prev);
                                      next.delete(r.url);
                                      return next;
                                    }),
                                  );
                                }}
                              >
                                <Gauge className="w-3 h-3" />
                              </button>
                            </TooltipTrigger>
                            <TooltipContent side="top">{t('updater.retest')}</TooltipContent>
                          </Tooltip>
                        </TooltipProvider>
                      )}
                    </>
                  ) : (
                    <span className="text-[var(--color-error)]">{t('updater.mirrorUnavailable')}</span>
                  )}
                </span>
              </div>
            );
          })}

          {results.length === 0 && !speedTesting && (
            <div className="text-[11px] text-[var(--color-text-muted)] text-center py-2">
              {t('updater.noMirrorAvailable')}
            </div>
          )}

          {speedTesting && (
            <div className="flex items-center justify-center gap-2 py-2">
              <Loader2 className="w-3 h-3 text-[var(--color-success)] animate-spin" />
              <span className="text-[11px] text-[var(--color-text-secondary)]">{t('updater.speedTesting')}</span>
            </div>
          )}

          {!speedTesting && results.length > 0 && (
            <button
              type="button"
              className="w-full text-[11px] text-[var(--color-text-muted)] hover:text-[var(--color-text-secondary)] transition-colors py-1"
              onClick={onTestSpeed}
            >
              {t('updater.retest')}
            </button>
          )}

          <div className="pt-1 border-t border-[var(--color-border)]/50">
            <p className="text-[10px] text-[var(--color-text-muted)] mb-1">{t('updater.addCustomMirror')}</p>
            <div className="flex gap-1.5">
              <Input
                className="h-6 text-[11px] flex-1 min-w-0"
                placeholder={t('updater.mirrorName')}
                value={newName}
                onChange={(e) => setNewName(e.target.value)}
              />
              <Input
                className="h-6 text-[11px] flex-[2] min-w-0"
                placeholder={t('updater.mirrorUrl')}
                value={newUrl}
                onChange={(e) => {
                  setNewUrl(e.target.value);
                  if (mirrorUrlError) setMirrorUrlError(null);
                }}
              />
              <Button
                variant="ghost"
                size="sm"
                aria-label={t('updater.addMirror')}
                className="h-6 w-6 p-0 shrink-0"
                onClick={handleAdd}
                disabled={!newName.trim() || !newUrl.trim()}
              >
                <Plus className="w-3 h-3" />
              </Button>
            </div>
            {mirrorUrlError && (
              <p role="alert" className="text-[10px] text-[var(--color-error)] mt-1">
                {mirrorUrlError}
              </p>
            )}
          </div>
        </div>
      )}
    </div>
  );
};

// --- Update Checker Dialog ---

interface UpdateCheckerDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  officialStatus: ChannelStatus;
  mirrorStatus: ChannelStatus;
  updateInfo: UpdateInfo | null;
  mirrorVersion: string | null;
  officialError: string;
  mirrorError: string;
  onOfficialDownload: () => void;
  onMirrorDownload: () => void;
  mirrorTestResults: MirrorTestResult[];
  selectedMirror: MirrorSource | null;
  speedTesting: boolean;
  onTestSpeed: () => void;
  onAddCustomMirror: (name: string, url: string) => Promise<void>;
  onRemoveCustomMirror: (name: string) => Promise<void>;
  onSelectMirror: (mirror: MirrorSource) => Promise<void>;
  onSpeedTestSingle: (mirrorUrl: string) => Promise<void>;
}

export const UpdateCheckerDialog: FC<UpdateCheckerDialogProps> = ({
  open,
  onOpenChange,
  officialStatus,
  mirrorStatus,
  updateInfo,
  mirrorVersion,
  officialError,
  mirrorError,
  onOfficialDownload,
  onMirrorDownload,
  mirrorTestResults,
  selectedMirror,
  speedTesting,
  onTestSpeed,
  onAddCustomMirror,
  onRemoveCustomMirror,
  onSelectMirror,
  onSpeedTestSingle,
}) => {
  const { t } = useTranslation();

  const showNotes = updateInfo && updateInfo.notes.length > 0 &&
    (officialStatus === 'available' || mirrorStatus === 'available');

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[580px] p-0">
        <DialogHeader className="p-5 pb-0">
          <div className="flex items-center gap-3">
            <div className="w-10 h-10 rounded-lg bg-[var(--color-accent)]/10 flex items-center justify-center">
              <Rocket className="w-5 h-5 text-[var(--color-accent)]" />
            </div>
            <div>
              <DialogTitle className="text-lg">{t('updater.checkForUpdates')}</DialogTitle>
              <DialogDescription className="text-xs text-[var(--color-text-muted)] mt-0.5">
                {updateInfo?.currentVersion
                  ? t('updater.currentVersion', { version: updateInfo.currentVersion })
                  : ''}
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        {/* Two-column channels */}
        <div className="px-5 py-4">
          <div className="flex gap-3">
            <ChannelCard
              title={t('updater.officialChannel')}
              subtitle="GitHub Releases"
              icon={<Github className="w-4 h-4 text-[var(--color-accent)]" />}
              status={officialStatus}
              version={updateInfo?.version}
              error={officialError}
              buttonLabel={t('updater.updateNow')}
              onAction={onOfficialDownload}
              accentColor="blue"
            />
            <ChannelCard
              title={t('updater.mirrorChannel')}
              subtitle={selectedMirror?.name ?? 'GHProxy'}
              icon={<Globe className="w-4 h-4 text-[var(--color-success)]" />}
              status={mirrorStatus}
              version={mirrorVersion ?? updateInfo?.version}
              error={mirrorError}
              buttonLabel={selectedMirror ? t('updater.downloadVia', { name: selectedMirror.name }) : t('updater.mirrorDownload')}
              onAction={onMirrorDownload}
              accentColor="emerald"
            />
          </div>

          {/* Mirror List Panel */}
          <MirrorListPanel
            results={mirrorTestResults}
            selectedMirror={selectedMirror}
            speedTesting={speedTesting}
            onTestSpeed={onTestSpeed}
            onAddCustomMirror={onAddCustomMirror}
            onRemoveCustomMirror={onRemoveCustomMirror}
            onSelectMirror={onSelectMirror}
            onSpeedTestSingle={onSpeedTestSingle}
          />
        </div>

        {/* Release Notes (shown if any channel found update) */}
        {showNotes && (
          <div className="px-5 pb-4">
            <div className="rounded-lg bg-[var(--color-bg-surface)] border border-[var(--color-border)]/50 p-3 max-h-[200px] overflow-y-auto">
              <p className="text-[11px] font-medium text-[var(--color-text-secondary)] mb-1.5 uppercase tracking-wider">{t('updater.releaseNotes')}</p>
              <SimpleMarkdown content={updateInfo!.notes.join('\n')} />
            </div>
          </div>
        )}

        {/* Footer */}
        <div className="px-5 pb-5 flex items-center justify-between">
          <div className="text-[11px] text-[var(--color-text-muted)]">
            {updateInfo?.date && t('updater.releaseDate', { date: updateInfo.date })}
          </div>
          <Button variant="secondary" size="sm" onClick={() => onOpenChange(false)}>
            {t('common.close')}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
};
