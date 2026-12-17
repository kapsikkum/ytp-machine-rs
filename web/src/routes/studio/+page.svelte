<script lang="ts">
  import { beforeNavigate, goto } from '$app/navigation';
  import { page } from '$app/state';
  import { api, ApiError, errorText, type PreviewInfo } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import { ProjectHistory } from '#lib/history.ts';
  import { clipLabel, hasPicture, mixOf, projectDuration, toTimelineTracks, type ClipNote, type Effect, type Place, type Project, type ProjectClip, type ProjectMeta, type ProjectTrack, type StoredProject } from '#lib/project.ts';
  import { persisted } from '#lib/store.ts';
  import { MIN_CLIP, canSplitClip, clampMidiPitch, cleanLabel, gapAround, mediaClipFor, mediaCompatibility, midiNoteName, nextClipId, noteClipFor, roomAt, round6, splitClipAt } from '#lib/studio.ts';
  import { type Track, type TrackKind } from '#lib/timeline.ts';
  import type { MediaAsset } from '#lib/types.ts';
  import { corpora, selectedVoice } from '#lib/voice.ts';
  import { jobEvents, subscribeTopic } from '#lib/ws.ts';
  import TopBar from '#lib/components/TopBar.svelte';
  import EffectsPanel from '#lib/components/studio/EffectsPanel.svelte';
  import MediaPickerDialog from '#lib/components/studio/MediaPickerDialog.svelte';
  import PreviewPane from '#lib/components/studio/PreviewPane.svelte';
  import StartPrompt from '#lib/components/studio/StartPrompt.svelte';
  import StudioDock from '#lib/components/studio/StudioDock.svelte';
  import Timeline from '#lib/components/timeline/Timeline.svelte';
  import ShareDialog from '#lib/components/ShareDialog.svelte';
  import ExportDialog from '#lib/components/ExportDialog.svelte';

  // The Studio: a multi-track arrangement over a stored project. `?project=<id>`
  // opens one (what "Open in Studio" on the Say and Song pages makes). With no
  // project open there is no timeline to pretend to edit: the page creates a
  // blank project or lists the recent ones. A project's tracks and clips are
  // drawn by time, and the preview plays the window under the playhead,
  // rendered on the server.
  const projectId = $derived.by(() => {
    const n = Number(page.url.searchParams.get('project'));
    return Number.isInteger(n) && n > 0 ? n : null;
  });

  let stored = $state<StoredProject | null>(null);
  let project = $state<Project | null>(null);
  // Undo/redo over the editable state, mirroring the Rust `History`. The
  // stack itself is not reactive; `undoable`/`redoable` expose its edges.
  let history: ProjectHistory | null = null;
  let undoable = $state(false);
  let redoable = $state(false);
  let dirty = $state(false);
  let loading = $state(false);
  let loadError = $state('');
  let recent = $state<ProjectMeta[]>([]);

  let playhead = $state(0);
  let playing = $state(false);
  let selected = $state<string | null>(null);
  // The clip whose effects the panel edits: its track and clip ids.
  let selectedClip = $state<{ track: string; clip: string } | null>(null);
  let selectedClips = $state<string[]>([]);
  let copiedEffects = $state<Effect[] | null>(null);
  let sideTab = $state<'inspector' | 'say' | 'ytpmv' | 'media'>('inspector');
  let mediaInsertMode = $state<'playhead' | 'end'>('playhead');
  let mediaUploading = $state(false);
  let sharing = $state(false);
  let pickingMedia = $state(false);
  let mediaAssets = $state<MediaAsset[]>([]);
  let note = $state('');
  let noteIsError = $state(false);
  let lastPreview = $state('');
  // The timing fields are drafts until their set button commits them, so a
  // half-typed number never lands in the project (or its undo history).
  let startDraft = $state<string | number>('');
  let durationDraft = $state<string | number>('');
  // The selected track's name and volume are drafts the track toolbar commits,
  // exactly like the clip's timing fields.
  let trackNameDraft = $state('');
  let trackVolumeDraft = $state<string | number>('');

  const autosave = persisted<boolean>('ytp-studio-autosave', true);
  let saving = $state(false);
  let editSeq = 0;
  let editTick = $state(0);
  let autosaveFailedSeq = -1;

  // Renaming happens in place: the subbar turns the name into a field the
  // visitor types, and only the new name is posted (crates/ytp-server/src/
  // projects.rs takes name and revision together). Deleting is the owner's
  // alone, so both wait on one busy flag while the request runs.
  let renaming = $state(false);
  let renameValue = $state('');
  let projectBusy = $state(false);

  function refreshRecent() {
    if (!$can('project.read')) {
      recent = [];
      return;
    }
    api.projects.list().then((l) => (recent = l)).catch(() => {});
  }

  // Always keep recent projects loaded when signed in so the subbar project
  // switcher is available even while a project is open.
  $effect(() => {
    const readable = $can('project.read');
    void projectId;
    if (!readable) {
      recent = [];
      return;
    }
    let live = true;
    api.projects
      .list()
      .then((l) => {
        if (live) recent = l;
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  });

  // Load the project named in the address; list the recent ones when none is.
  $effect(() => {
    const id = projectId;
    stored = null;
    project = null;
    history = null;
    undoable = false;
    redoable = false;
    dirty = false;
    saving = false;
    editSeq = 0;
    editTick = 0;
    autosaveFailedSeq = -1;
    loadError = '';
    playhead = 0;
    playing = false;
    selected = null;
    selectedClip = null;
    selectedClips = [];
    sharing = false;
    pickingMedia = false;
    note = '';
    addNote = '';
    lastPreview = '';
    renaming = false;
    renameValue = '';
    projectBusy = false;
    cancelMove();
    loading = false;
    if (id === null) return;
    loading = true;
    let live = true;
    api.projects
      .get(id)
      .then((r) => {
        if (!live) return;
        stored = r;
        project = r.project;
        history = new ProjectHistory(r.project);
        syncHistory();
      })
      .catch((e) => {
        if (live) loadError = e instanceof ApiError && e.status === 404 ? 'There is no such project, or it is not shared with you.' : errorText(e);
      })
      .finally(() => {
        if (live) loading = false;
      });
    return () => {
      live = false;
    };
  });

  // Load uploaded media metadata in the background so the inspector can display
  // duration/dimensions/codecs and clamp source spans for media clips.
  $effect(() => {
    const id = projectId;
    const canMedia = $can('media.install');
    if (id === null || !canMedia) {
      mediaAssets = [];
      return;
    }
    let live = true;
    api.media
      .list()
      .then((l) => {
        if (live) mediaAssets = l;
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  });

  // crates/ytp-core/src/timeline.rs: validate() rejects a document with more.
  const MAX_TRACKS = 256;

  // A blank project: one video track and one voice track, with the top bar's
  // voice as the project corpus. The server assigns the id and revision.
  const SIZES: Record<'480' | '720' | '1080', [number, number]> = {
    '480': [640, 480],
    '720': [1280, 720],
    '1080': [1920, 1080]
  };
  let newName = $state('');
  let newSize = $state<'480' | '720' | '1080'>('480');
  let creating = $state(false);
  let createError = $state('');

  async function createProject(e: SubmitEvent) {
    e.preventDefault();
    if (creating) return;
    const name = newName.trim() || 'untitled';
    const [width, height] = SIZES[newSize];
    const p: Project = {
      version: 1, // crates/ytp-core/src/timeline.rs: PROJECT_VERSION
      name,
      corpus: $selectedVoice || '',
      fps: 30,
      width,
      height,
      captions: false,
      tracks: [
        { id: 'v1', kind: 'video', name: 'Video 1', mute: false, solo: false, volume: 1, generated: false, clips: [] },
        { id: 'a1', kind: 'audio', name: 'Voice 1', mute: false, solo: false, volume: 1, generated: false, clips: [] }
      ]
    };
    creating = true;
    createError = '';
    try {
      const r = await api.projects.create(p, name);
      newName = '';
      await goto(`/studio?project=${r.id}`);
    } catch (err) {
      createError = errorText(err);
    } finally {
      creating = false;
    }
  }

  // With a project open the track is a real ProjectTrack (video or audio;
  // voice/music both map to the project's audio kind), so it can be saved.
  function addTrack(kind: TrackKind) {
    if (!project) return;
    const pk = kind === 'video' ? 'video' : kind === 'voice' || kind === 'audio' ? 'audio' : null;
    if (!pk || !canWrite || project.tracks.length >= MAX_TRACKS) return;
    const label = pk === 'video' ? 'Video' : kind === 'voice' ? 'Voice' : 'Music';
    const n = project.tracks.filter((t) => t.kind === pk).length + 1;
    const base = pk === 'video' ? 'v' : 'a';
    let id = `${base}${n}`;
    for (let i = n + 1; project.tracks.some((t) => t.id === id); i += 1) id = `${base}${i}`;
    project.tracks.push({ id, kind: pk, name: `${label} ${n}`, mute: false, solo: false, volume: 1, generated: false, clips: [] });
    selected = id;
    dirty = true;
    record();
  }

  // The selected track, when it can host a generated clip: the server expands
  // one on a video track only (crates/ytp-server/src/projects.rs).
  const videoTrack = $derived(project?.tracks.find((t) => t.id === selected && t.kind === 'video') ?? null);

  // The selected track whatever its kind: the track toolbar renames, volumes,
  // reorders and deletes it.
  const selectedTrack = $derived(project?.tracks.find((t) => t.id === selected) ?? null);

  // A generated clip is the cheapest clip to author: a prompt and a seed, and
  // the server cuts it at render/preview time. Its duration here is only a
  // placeholder - the expansion's real length wins and later clips on the track
  // shift to fit - so the panel says that instead of pretending to know the
  // length. Only `ytp` is offered: the server expands no other kind yet.
  const GENERATED_PLACEHOLDER = 2;
  // Why the last "+ media" or "+ note" click added nothing; shown by the toolbar.
  let addNote = $state('');
  let notePitchDraft = $state<string | number>(60);
  let noteDurationDraft = $state<string | number>(0.25);

  function nextTrackId(p: Project, kind: 'video' | 'audio'): string {
    const base = kind === 'video' ? 'v' : 'a';
    let n = p.tracks.filter((t) => t.kind === kind).length + 1;
    while (p.tracks.some((t) => t.id === `${base}${n}`)) n += 1;
    return `${base}${n}`;
  }

  function clipsOverlap(existing: ProjectClip[], start: number, end: number): boolean {
    return existing.some((c) => start < c.start + c.duration - 1e-6 && end > c.start + 1e-6);
  }

  function insertPlannedProject(planned: Project, mode: 'playhead' | 'append', label: string) {
    if (!project || !canWrite) return;
    const offset = mode === 'playhead' ? (Number.isFinite(playhead) ? Math.max(0, round6(playhead)) : 0) : round6(projectDuration(project));
    const incoming = planned.tracks.filter((t) => t.clips.length > 0);
    if (incoming.length === 0) {
      note = `no clips in ${label} plan`;
      noteIsError = false;
      return;
    }

    let addedClips = 0;
    let firstInserted: { track: string; clip: string } | null = null;
    let truncated = false;
    const canReuseSingleSay = label === 'say' && planned.tracks.length === 1 && incoming[0].kind === 'video';

    for (const srcTrack of incoming) {
      let target: ProjectTrack | null = null;
      if (canReuseSingleSay) {
        const candidates = [
          ...(videoTrack && !videoTrack.generated ? [videoTrack] : []),
          ...project.tracks.filter((t) => t.kind === 'video' && !t.generated && t.id !== videoTrack?.id)
        ];
        for (const cand of candidates) {
          const fits = srcTrack.clips.every((c) => {
            const s = round6(Math.max(0, c.start + offset));
            return !clipsOverlap(cand.clips, s, round6(s + c.duration));
          });
          if (fits) {
            target = cand;
            break;
          }
        }
      }

      if (!target) {
        if (project.tracks.length >= MAX_TRACKS) {
          truncated = true;
          break;
        }
        const id = nextTrackId(project, srcTrack.kind);
        target = {
          id,
          kind: srcTrack.kind,
          name: srcTrack.name || `${srcTrack.kind === 'video' ? 'Video' : 'Audio'} ${id}`,
          mute: srcTrack.mute,
          solo: srcTrack.solo,
          volume: srcTrack.volume,
          ...(srcTrack.part !== undefined ? { part: srcTrack.part } : {}),
          generated: srcTrack.generated,
          clips: []
        };
        project.tracks.push(target);
      }

      for (const srcClip of srcTrack.clips) {
        const id = nextClipId(project);
        const copy = structuredClone(srcClip) as ProjectClip;
        copy.id = id;
        copy.start = round6(Math.max(0, copy.start + offset));
        target.clips.push(copy);
        addedClips += 1;
        if (!firstInserted) firstInserted = { track: target.id, clip: id };
      }
    }

    if (addedClips === 0) {
      note = truncated ? `track limit reached (${MAX_TRACKS})` : `no clips in ${label} plan`;
      noteIsError = truncated;
      return;
    }

    if (!project.corpus && planned.corpus) project.corpus = planned.corpus;
    if (firstInserted) {
      selected = firstInserted.track;
      selectedClip = firstInserted;
    }
    addNote = '';
    dirty = true;
    record();
    note = truncated
      ? `added ${addedClips} clip${addedClips === 1 ? '' : 's'} from ${label} (track limit ${MAX_TRACKS} reached)`
      : `added ${addedClips} clip${addedClips === 1 ? '' : 's'} from ${label}`;
    noteIsError = false;
  }

  function addGeneratedFromDock(prompt: string, voice: string, mode: 'playhead' | 'append' = 'playhead') {
    if (!project || !canWrite) return;
    const text = prompt.trim();
    if (!text) return;

    let track =
      videoTrack ??
      project.tracks.find((t) => t.kind === 'video' && !t.generated) ??
      project.tracks.find((t) => t.kind === 'video') ??
      null;

    if (!track) {
      if (project.tracks.length >= MAX_TRACKS) {
        note = `track limit reached (${MAX_TRACKS})`;
        noteIsError = true;
        return;
      }
      const id = nextTrackId(project, 'video');
      track = { id, kind: 'video', name: `Video ${id.slice(1)}`, mute: false, solo: false, volume: 1, generated: false, clips: [] };
      project.tracks.push(track);
    }

    let start: number;
    let duration: number;
    if (mode === 'append') {
      const trackEnd = track.clips.reduce((m, c) => Math.max(m, c.start + c.duration), 0);
      start = round6(Math.max(projectDuration(project), trackEnd));
      duration = GENERATED_PLACEHOLDER;
    } else {
      const at = Number.isFinite(playhead) ? Math.max(0, playhead) : 0;
      const room = roomAt(track.clips, at);
      if (room !== null && room >= MIN_CLIP) {
        start = round6(at);
        duration = round6(Math.min(GENERATED_PLACEHOLDER, room));
      } else {
        start = round6(track.clips.reduce((m, c) => Math.max(m, c.start + c.duration), 0));
        duration = GENERATED_PLACEHOLDER;
      }
    }

    const id = nextClipId(project);
    track.clips.push({
      id,
      start,
      duration,
      source: {
        type: 'generated',
        kind: 'ytp',
        prompt: text,
        options: {},
        seed: '',
        corpus: voice || undefined
      },
      effects: []
    });
    selected = track.id;
    selectedClip = { track: track.id, clip: id };
    selectedClips = [`${track.id}:${id}`];
    addNote = '';
    dirty = true;
    record();
    note = 'added generated clip';
    noteIsError = false;
  }

  function insertMediaFromDock(asset: MediaAsset, mode: 'playhead' | 'append') {
    if (!project || !canWrite) return;
    mediaAssets = [...mediaAssets.filter((a) => a.id !== asset.id), asset];

    const assetDur =
      asset.duration !== undefined && Number.isFinite(asset.duration) && asset.duration >= MIN_CLIP
        ? round6(asset.duration)
        : null;
    if (assetDur === null) {
      note = `"${asset.name}" has no playable duration`;
      noteIsError = true;
      return;
    }

    const start =
      mode === 'playhead'
        ? Number.isFinite(playhead)
          ? Math.max(0, round6(playhead))
          : 0
        : round6(projectDuration(project));
    const end = round6(start + assetDur);

    let target: ProjectTrack | null =
      videoTrack && !videoTrack.generated && !clipsOverlap(videoTrack.clips, start, end)
        ? videoTrack
        : null;

    if (!target) {
      if (project.tracks.length >= MAX_TRACKS) {
        note = `track limit reached (${MAX_TRACKS})`;
        noteIsError = true;
        return;
      }
      const tid = nextTrackId(project, 'video');
      target = {
        id: tid,
        kind: 'video',
        name: `Video ${tid.slice(1)}`,
        mute: false,
        solo: false,
        volume: 1,
        generated: false,
        clips: []
      };
      project.tracks.push(target);
    }

    const id = nextClipId(project);
    target.clips.push({
      id,
      start,
      duration: assetDur,
      source: { type: 'media', asset: asset.id, in: 0, out: assetDur },
      effects: [],
      label: cleanLabel(asset.name)
    });
    selected = target.id;
    selectedClip = { track: target.id, clip: id };
    addNote = '';
    dirty = true;
    record();
    note = `added "${asset.name}" to timeline`;
    noteIsError = false;
  }

  function addMediaClip(asset: MediaAsset, placement: 'playhead' | 'end') {
    if (!project || !canWrite || !selectedTrack) return;
    const id = nextClipId(project);
    const clip = mediaClipFor(asset, selectedTrack.clips, playhead, id, placement);
    if (!clip) {
      addNote = 'no room for a new clip here';
      return;
    }
    addNote = '';
    selectedTrack.clips.push(clip);
    selected = selectedTrack.id;
    selectedClip = { track: selectedTrack.id, clip: id };
    pickingMedia = false;
    dirty = true;
    record();
  }

  function addNoteClip() {
    if (!project || !canWrite || !selectedTrack?.generated) return;
    const pitch = clampMidiPitch(Number(notePitchDraft));
    const rawDur = Number(noteDurationDraft);
    const dur = Math.max(MIN_CLIP, Number.isFinite(rawDur) && rawDur > 0 ? rawDur : 0.25);
    const clip = noteClipFor($state.snapshot(selectedTrack) as ProjectTrack, playhead, nextClipId(project), pitch, dur);
    selectedTrack.clips.push(clip);
    selected = selectedTrack.id;
    selectedClip = { track: selectedTrack.id, clip: clip.id };
    selectedClips = [`${selectedTrack.id}:${clip.id}`];
    addNote = '';
    dirty = true;
    record();
  }

  async function onMediaTabUpload(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    const files = input.files;
    if (!files || files.length === 0 || mediaUploading || !canWrite || !$can('media.install')) {
      input.value = '';
      return;
    }
    mediaUploading = true;
    note = `uploading ${files.length} file${files.length === 1 ? '' : 's'}…`;
    noteIsError = false;
    try {
      let uploaded = 0;
      for (const file of Array.from(files)) {
        const asset = await api.media.upload(file);
        mediaAssets = [asset, ...mediaAssets.filter((a) => a.id !== asset.id)];
        uploaded += 1;
      }
      note = `uploaded ${uploaded} media file${uploaded === 1 ? '' : 's'}`;
      noteIsError = false;
    } catch (err) {
      note = errorText(err);
      noteIsError = true;
    } finally {
      input.value = '';
      mediaUploading = false;
    }
  }

  function addMediaFromTab(asset: MediaAsset) {
    if (!project || !canWrite) return;
    const target =
      (selectedTrack && mediaCompatibility(asset, selectedTrack.kind) === null ? selectedTrack : null) ??
      project.tracks.find((t) => mediaCompatibility(asset, t.kind) === null) ??
      null;
    if (!target) {
      insertMediaFromDock(asset, mediaInsertMode === 'end' ? 'append' : 'playhead');
      return;
    }
    const id = nextClipId(project);
    const clip = mediaClipFor(asset, target.clips, playhead, id, mediaInsertMode);
    if (!clip) {
      note = 'no room for a new clip here';
      noteIsError = true;
      return;
    }
    target.clips.push(clip);
    selected = target.id;
    selectedClip = { track: target.id, clip: id };
    selectedClips = [`${target.id}:${id}`];
    dirty = true;
    record();
    note = `added "${asset.name}" to ${target.name || target.id}`;
    noteIsError = false;
  }

  async function handleFileDrop(files: FileList, trackId: string, time: number) {
    if (!project || !canWrite || !$can('media.install') || files.length === 0) return;
    const track = project.tracks.find((t) => t.id === trackId);
    if (!track) return;
    let cursor = round6(Math.max(0, Number.isFinite(time) ? time : 0));
    let added = 0;
    note = `uploading ${files.length} file${files.length === 1 ? '' : 's'}…`;
    noteIsError = false;
    try {
      for (const file of Array.from(files)) {
        const asset = await api.media.upload(file);
        mediaAssets = [asset, ...mediaAssets.filter((a) => a.id !== asset.id)];
        const reason = mediaCompatibility(asset, track.kind);
        if (reason !== null) {
          note = `${asset.name}: ${reason}`;
          noteIsError = true;
          continue;
        }
        const id = nextClipId(project);
        const clip =
          mediaClipFor(asset, track.clips, cursor, id, 'playhead') ??
          mediaClipFor(asset, track.clips, cursor, id, 'end');
        if (!clip) continue;
        track.clips.push(clip);
        cursor = round6(clip.start + clip.duration);
        selected = track.id;
        selectedClip = { track: track.id, clip: clip.id };
        selectedClips = [`${track.id}:${clip.id}`];
        added += 1;
      }
      if (added > 0) {
        dirty = true;
        record();
        note = `added ${added} clip${added === 1 ? '' : 's'} from drop`;
        noteIsError = false;
      }
    } catch (e) {
      note = errorText(e);
      noteIsError = true;
    }
  }

  const tracks = $derived<Track[]>(project ? toTimelineTracks(project) : []);
  const trackVolumes = $derived<Record<string, number>>(
    project ? Object.fromEntries(project.tracks.map((t) => [t.id, t.volume])) : {}
  );
  const duration = $derived(project ? Math.max(1, projectDuration(project) + (stored?.kind === 'song' ? 0.8 : 0)) : 0);
  const canWrite = $derived(!!stored && stored.access !== 'read' && $can('project.write'));
  const tooManyTracks = $derived(!!project && project.tracks.length >= MAX_TRACKS);

  // The clip under the timeline selection, or null when none is selected (or
  // the one that was is gone).
  const selection = $derived.by(() => {
    const s = selectedClip;
    if (!project || !s) return null;
    const track = project.tracks.find((t) => t.id === s.track);
    return track?.clips.find((c) => c.id === s.clip) ?? null;
  });

  const selectedMediaAsset = $derived.by(() => {
    if (!selection || selection.source.type !== 'media') return null;
    const assetId = selection.source.asset;
    return mediaAssets.find((a) => a.id === assetId) ?? null;
  });

  const isUpperVideoClip = $derived.by(() => {
    if (!project || !selection || !selectedTrack) return false;
    if (selectedTrack.kind !== 'video' || !hasPicture(selection)) return false;
    const videoTracks = project.tracks.filter((t) => t.kind === 'video');
    return videoTracks.findIndex((t) => t.id === selectedTrack.id) > 0;
  });

  const pipPlace = $derived<Place | null>(
    isUpperVideoClip && selection ? (selection.place ?? { x: 0.48, y: 0.48, w: 0.5, h: 0.5 }) : null
  );
  const pipEditable = $derived(Boolean(canWrite && isUpperVideoClip));

  const splitCheck = $derived(canSplitClip(selection, playhead));

  // Keep the timing drafts in step with the selected clip: a drag, an undo or
  // opening another project changes start/duration too. Typing does not touch
  // the model, so this never fights the visitor while the field is being edited.
  $effect(() => {
    const s = selection;
    if (!s) return;
    startDraft = s.start.toFixed(3);
    durationDraft = s.duration.toFixed(3);
  });

  // Same for the selected track: a new selection, an undo or another project
  // puts its real name and volume back in the fields before the visitor types.
  $effect(() => {
    const t = selectedTrack;
    if (!t) return;
    trackNameDraft = t.name;
    trackVolumeDraft = t.volume;
  });

  // Effects edits from the panel: change the clip, then record the state so
  // undo brings the old effects back; `dirty` makes the save button persist it.
  function setEffects(effects: Effect[]) {
    if (!project || !selectedClip) return;
    const { track: trackId, clip: clipId } = selectedClip;
    const track = project.tracks.find((t) => t.id === trackId);
    const clip = track?.clips.find((c) => c.id === clipId);
    if (!clip) return;
    clip.effects = effects;
    dirty = true;
    record();
  }

  // The picture-in-picture box of the selected clip: the panel offers fixed
  // boxes only, so the server's place checks cannot be broken. Clearing the box
  // is `undefined` (never written), which hands the clip back to the renderer's
  // default. One snapshot per pick, exactly like an effects edit; the snapshot
  // holds the whole project, so undo restores the previous box (or its absence).
  function setPlace(place: Place | undefined) {
    if (!project || !selectedClip) return;
    const { track: trackId, clip: clipId } = selectedClip;
    const track = project.tracks.find((t) => t.id === trackId);
    const clip = track?.clips.find((c) => c.id === clipId);
    if (!clip) return;
    clip.place = place;
    dirty = true;
    record();
  }

  // The whole source of a generated clip is its prompt, seed and optional corpus:
  // the panel has clamped prompt/seed to what the server accepts, and empty corpus
  // maps to `undefined` so the project's default corpus is used.
  function setGenerated(field: 'prompt' | 'seed' | 'corpus', value: string) {
    if (!project || !selectedClip) return;
    const { track: trackId, clip: clipId } = selectedClip;
    const track = project.tracks.find((t) => t.id === trackId);
    const clip = track?.clips.find((c) => c.id === clipId);
    if (!clip || clip.source.type !== 'generated') return;
    const source = clip.source;
    if (field === 'corpus') {
      const next = value || undefined;
      if (source.corpus === next) return;
      clip.source = { ...source, corpus: next };
    } else {
      if (source[field] === value) return;
      clip.source = field === 'prompt' ? { ...source, prompt: value } : { ...source, seed: value };
    }
    dirty = true;
    record();
  }

  function toggleCaptions() {
    if (!project || !canWrite) return;
    project.captions = !project.captions;
    dirty = true;
    record();
  }

  function setLabel(label: string | undefined) {
    if (!project || !selectedClip || !canWrite) return;
    const { track: trackId, clip: clipId } = selectedClip;
    const track = project.tracks.find((t) => t.id === trackId);
    const clip = track?.clips.find((c) => c.id === clipId);
    if (!clip) return;
    clip.label = label;
    dirty = true;
    record();
  }

  function setCaption(text: string | undefined) {
    if (!project || !selectedClip || !canWrite) return;
    const { track: trackId, clip: clipId } = selectedClip;
    const track = project.tracks.find((t) => t.id === trackId);
    const clip = track?.clips.find((c) => c.id === clipId);
    if (!clip) return;
    // Clear per-word timings whenever the author edits caption text so the
    // renderer uses `subtitle` rather than stale `subtitle_words`.
    clip.caption = text ? { text, words: [] } : undefined;
    dirty = true;
    record();
  }

  function setSourceSpan(in_: number, out: number) {
    if (!project || !selectedClip || !canWrite) return;
    const { track: trackId, clip: clipId } = selectedClip;
    const track = project.tracks.find((t) => t.id === trackId);
    const clip = track?.clips.find((c) => c.id === clipId);
    if (!clip || (clip.source.type !== 'media' && clip.source.type !== 'corpus_clip')) return;
    clip.source = { ...clip.source, in: in_, out };
    dirty = true;
    record();
  }

  function setClipNote(next: ClipNote) {
    if (!project || !selectedClip || !canWrite) return;
    const { track: trackId, clip: clipId } = selectedClip;
    const track = project.tracks.find((t) => t.id === trackId);
    const clip = track?.clips.find((c) => c.id === clipId);
    if (!clip) return;
    clip.note = next;
    if (clip.source.type === 'synth' && clip.source.notes.length > 0) {
      clip.source.notes[0].pitch = next.pitch;
      clip.source.notes[0].velocity = next.velocity;
    }
    dirty = true;
    record();
  }

  // Moving the selected clip to another track of its own kind (video to video,
  // audio to audio). The clip keeps its time, so it may now overlap a clip on
  // its new track: that is legal and composites as picture-in-picture. Only the
  // clip object moves, ids and all, so nothing is clamped or renumbered.
  function neighborTrack(dir: -1 | 1): { id: string; name: string } | null {
    const s = selectedClip;
    if (!project || !s) return null;
    const at = project.tracks.findIndex((t) => t.id === s.track);
    if (at < 0) return null;
    const kind = project.tracks[at].kind;
    for (let i = at + dir; i >= 0 && i < project.tracks.length; i += dir) {
      const t = project.tracks[i];
      if (t.kind === kind) return { id: t.id, name: t.name || t.id };
    }
    return null;
  }
  const upTrack = $derived.by(() => neighborTrack(-1));
  const downTrack = $derived.by(() => neighborTrack(1));

  function moveSelectedTo(trackId: string) {
    const s = selectedClip;
    if (!project || !s || !canWrite) return;
    const from = project.tracks.find((t) => t.id === s.track);
    const to = project.tracks.find((t) => t.id === trackId);
    if (!from || !to || from.id === to.id || from.kind !== to.kind) return;
    const i = from.clips.findIndex((c) => c.id === s.clip);
    if (i < 0) return;
    const [clip] = from.clips.splice(i, 1);
    to.clips.push(clip);
    selectedClip = { track: to.id, clip: clip.id };
    selected = to.id;
    dirty = true;
    record();
  }

  const clamp = (v: number, lo: number, hi: number) => Math.min(Math.max(v, lo), hi);

  // Commit a typed start or length: clamped to the gap on its track, then one
  // undo snapshot per committed change. The draft is written back from the
  // model so a clamped (or rejected) value never stays on screen as a lie.
  function applyTiming(field: 'start' | 'duration', raw: string) {
    if (!project || !selection || !selectedClip || !canWrite) return;
    const s = selectedClip;
    const track = project.tracks.find((t) => t.id === s.track);
    if (!track) return;
    const clip = track.clips.find((c) => c.id === s.clip);
    if (!clip) return;
    const n = Number(raw);
    const current = field === 'start' ? clip.start : clip.duration;
    if (!Number.isFinite(n)) {
      if (field === 'start') startDraft = current.toFixed(3);
      else durationDraft = current.toFixed(3);
      return;
    }
    let changed = false;
    if (field === 'start') {
      const g = gapAround(track.clips, clip.id, clip.start, clip.start + clip.duration, track.generated);
      const hi = g.hi === Infinity ? Math.max(g.lo, n) : Math.max(g.lo, g.hi - clip.duration);
      const start = clamp(n, g.lo, hi);
      if (start !== clip.start) {
        clip.start = start;
        changed = true;
      }
    } else {
      const g = gapAround(track.clips, clip.id, clip.start, clip.start + clip.duration, track.generated);
      const max = g.hi === Infinity ? Math.max(MIN_CLIP, n) : Math.max(MIN_CLIP, g.hi - clip.start);
      const duration = clamp(n, MIN_CLIP, max);
      if (duration !== clip.duration) {
        clip.duration = duration;
        changed = true;
      }
    }
    if (changed) {
      dirty = true;
      record();
    }
    if (field === 'start') startDraft = clip.start.toFixed(3);
    else durationDraft = clip.duration.toFixed(3);
  }

  function selectClip(trackId: string, clipId: string, shiftKey = false) {
    const key = `${trackId}:${clipId}`;
    if (shiftKey) {
      const base =
        selectedClips.length > 0
          ? [...selectedClips]
          : selectedClip
            ? [`${selectedClip.track}:${selectedClip.clip}`]
            : [];
      const idx = base.indexOf(key);
      if (idx >= 0) base.splice(idx, 1);
      else base.push(key);
      selectedClips = base;
      selected = trackId;
      selectedClip = { track: trackId, clip: clipId };
    } else {
      selected = trackId;
      selectedClip = { track: trackId, clip: clipId };
      selectedClips = [key];
    }
    if (sideTab !== 'inspector') sideTab = 'inspector';
  }

  function selectAllOnTrack() {
    if (!project || !selectedTrack) return;
    selectedClips = selectedTrack.clips.map((c) => `${selectedTrack.id}:${c.id}`);
    if (selectedTrack.clips.length > 0) {
      selectedClip = { track: selectedTrack.id, clip: selectedTrack.clips[0].id };
    }
  }

  function copyEffectsById(trackId: string, clipId: string) {
    if (!project) return;
    const clip = project.tracks.find((t) => t.id === trackId)?.clips.find((c) => c.id === clipId);
    if (!clip) return;
    copiedEffects = structuredClone($state.snapshot(clip.effects)) as Effect[];
    note = `copied ${copiedEffects.length} effect${copiedEffects.length === 1 ? '' : 's'}`;
    noteIsError = false;
  }

  function pasteEffectsById(trackId: string, clipId: string) {
    if (!project || !canWrite || copiedEffects === null) return;
    const clip = project.tracks.find((t) => t.id === trackId)?.clips.find((c) => c.id === clipId);
    if (!clip) return;
    clip.effects = structuredClone($state.snapshot(copiedEffects)) as Effect[];
    dirty = true;
    record();
    note = 'pasted effects';
    noteIsError = false;
  }

  function copyEffectsFromSelection() {
    if (!selectedClip) return;
    copyEffectsById(selectedClip.track, selectedClip.clip);
  }

  function pasteEffectsToSelection() {
    if (!selectedClip) return;
    pasteEffectsById(selectedClip.track, selectedClip.clip);
  }

  function deleteClipById(trackId: string, clipId: string) {
    if (!project || !canWrite) return;
    const track = project.tracks.find((t) => t.id === trackId);
    if (!track) return;
    const i = track.clips.findIndex((c) => c.id === clipId);
    if (i < 0) return;
    track.clips.splice(i, 1);
    if (selectedClip?.track === trackId && selectedClip?.clip === clipId) selectedClip = null;
    selectedClips = selectedClips.filter((k) => k !== `${trackId}:${clipId}`);
    dirty = true;
    record();
  }

  // Remove the selected clip: the row loses it, and the selection forgets it.
  function deleteClip() {
    if (!selectedClip) return;
    deleteClipById(selectedClip.track, selectedClip.clip);
  }

  // Remove a clip and shift all subsequent clips on that track left by its duration.
  function rippleDeleteClip(trackId: string, clipId: string) {
    if (!project || !canWrite) return;
    const track = project.tracks.find((t) => t.id === trackId);
    if (!track) return;
    const i = track.clips.findIndex((c) => c.id === clipId);
    if (i < 0) return;
    const [removed] = track.clips.splice(i, 1);
    for (const c of track.clips) {
      if (c.start >= removed.start) {
        c.start = round6(Math.max(0, c.start - removed.duration));
      }
    }
    if (selectedClip?.track === trackId && selectedClip?.clip === clipId) selectedClip = null;
    selectedClips = selectedClips.filter((k) => k !== `${trackId}:${clipId}`);
    dirty = true;
    record();
  }

  function deleteSelectedClips(ripple = false) {
    if (!project || !canWrite) return;
    const keys =
      selectedClips.length > 0
        ? [...selectedClips]
        : selectedClip
          ? [`${selectedClip.track}:${selectedClip.clip}`]
          : [];
    if (keys.length === 0) return;
    const byTrack = new Map<string, Set<string>>();
    for (const k of keys) {
      const idx = k.indexOf(':');
      if (idx < 0) continue;
      const tid = k.slice(0, idx);
      const cid = k.slice(idx + 1);
      if (!byTrack.has(tid)) byTrack.set(tid, new Set());
      byTrack.get(tid)!.add(cid);
    }
    let changed = false;
    for (const [tid, cids] of byTrack) {
      const track = project.tracks.find((t) => t.id === tid);
      if (!track) continue;
      if (ripple) {
        const targets = track.clips
          .filter((c) => cids.has(c.id))
          .sort((a, b) => b.start - a.start);
        for (const removed of targets) {
          const idx = track.clips.findIndex((c) => c.id === removed.id);
          if (idx < 0) continue;
          track.clips.splice(idx, 1);
          for (const c of track.clips) {
            if (c.start >= removed.start) {
              c.start = round6(Math.max(0, c.start - removed.duration));
            }
          }
          changed = true;
        }
      } else {
        const before = track.clips.length;
        track.clips = track.clips.filter((c) => !cids.has(c.id));
        if (track.clips.length !== before) changed = true;
      }
    }
    if (!changed) return;
    selectedClip = null;
    selectedClips = [];
    dirty = true;
    record();
  }

  // Copy a clip to the end of its own track. The new clip starts after the last
  // one, so it can never overlap (the renderer refuses same-track overlaps),
  // and it takes the first free `c<n>` id so it is distinct.
  function duplicateClipById(trackId: string, clipId: string) {
    if (!project || !canWrite) return;
    const track = project.tracks.find((t) => t.id === trackId);
    if (!track) return;
    const clip = track.clips.find((c) => c.id === clipId);
    if (!clip) return;
    const id = nextClipId(project);
    const start = track.clips.reduce((m, c) => Math.max(m, c.start + c.duration), 0);
    const copy = structuredClone($state.snapshot(clip)) as ProjectClip;
    copy.id = id;
    copy.start = start;
    track.clips.push(copy);
    selected = track.id;
    selectedClip = { track: track.id, clip: id };
    selectedClips = [`${track.id}:${id}`];
    dirty = true;
    record();
  }

  function duplicateClip() {
    if (!selectedClip) return;
    duplicateClipById(selectedClip.track, selectedClip.clip);
  }

  function splitClipById(trackId: string, clipId: string) {
    if (!project || !canWrite) return;
    const track = project.tracks.find((t) => t.id === trackId);
    if (!track) return;
    const i = track.clips.findIndex((c) => c.id === clipId);
    if (i < 0) return;
    const snap = $state.snapshot(track.clips[i]) as ProjectClip;
    const check = canSplitClip(snap, playhead);
    const res = splitClipAt(snap, playhead, nextClipId(project));
    if (!res) {
      note = check.ok ? 'cannot split clip here' : check.reason;
      noteIsError = true;
      return;
    }
    track.clips.splice(i, 1, res.left, res.right);
    selected = track.id;
    selectedClip = { track: track.id, clip: res.right.id };
    selectedClips = [`${track.id}:${res.right.id}`];
    dirty = true;
    record();
  }

  function splitClip() {
    if (!selectedClip) return;
    splitClipById(selectedClip.track, selectedClip.clip);
  }

  function retrackClip(fromTrackId: string, clipId: string, toTrackId: string, start: number) {
    if (!project || !canWrite || fromTrackId === toTrackId) return;
    const from = project.tracks.find((t) => t.id === fromTrackId);
    const to = project.tracks.find((t) => t.id === toTrackId);
    if (!from || !to || from.kind !== to.kind) return;
    const i = from.clips.findIndex((c) => c.id === clipId);
    if (i < 0) return;
    const [clip] = from.clips.splice(i, 1);
    clip.start = round6(Math.max(0, Number.isFinite(start) ? start : clip.start));
    to.clips.push(clip);
    selected = to.id;
    selectedClip = { track: to.id, clip: clip.id };
    selectedClips = [`${to.id}:${clip.id}`];
    dirty = true;
    cancelMove();
    record();
  }

  function handleClipAction(
    action: 'split' | 'duplicate' | 'copy-fx' | 'paste-fx' | 'ripple-delete' | 'delete',
    trackId: string,
    clipId: string
  ) {
    if (action === 'copy-fx') {
      copyEffectsById(trackId, clipId);
      return;
    }
    if (!canWrite) return;
    switch (action) {
      case 'split':
        splitClipById(trackId, clipId);
        break;
      case 'duplicate':
        duplicateClipById(trackId, clipId);
        break;
      case 'paste-fx':
        pasteEffectsById(trackId, clipId);
        break;
      case 'ripple-delete':
        rippleDeleteClip(trackId, clipId);
        break;
      case 'delete':
        deleteClipById(trackId, clipId);
        break;
    }
  }

  // A clip dragged or trimmed on the timeline. The move lands in the project
  // and marks it unsaved; a drag fires many events, so the whole drag leaves at
  // most one undo snapshot. The timer is a fallback for a drag that pauses or
  // ends without its release event; once it has taken the drag's snapshot it
  // only refreshes it, so a 12-step drag still needs one Ctrl+Z.
  let moveTimer: ReturnType<typeof setTimeout> | undefined;
  let movePending = false; // this drag has changed the project
  let moveRecorded = false; // ... and the drag's one snapshot exists

  let volTimer: ReturnType<typeof setTimeout> | undefined;
  let volPending = false;

  function moveClip(trackId: string, clipId: string, start: number, length: number) {
    if (!project) return;
    const track = project.tracks.find((t) => t.id === trackId);
    const clip = track?.clips.find((c) => c.id === clipId);
    if (!clip || !Number.isFinite(start) || !Number.isFinite(length)) return;
    const s = Math.max(0, start);
    const d = Math.max(0.05, length);
    if (s === clip.start && d === clip.duration) return;
    clip.start = s;
    clip.duration = d;
    dirty = true;
    touch();
    movePending = true;
    if (moveTimer !== undefined) clearTimeout(moveTimer);
    moveTimer = setTimeout(() => {
      moveTimer = undefined;
      if (!movePending) return;
      movePending = false;
      if (moveRecorded) replaceMove();
      else {
        moveRecorded = true;
        record();
      }
    }, 250);
  }

  // Refresh the drag's snapshot in place, so intermediate states of the same
  // gesture never become undo steps of their own.
  function replaceMove() {
    if (!project || !history) return;
    history.replace($state.snapshot(project) as Project);
    syncHistory();
    touch();
  }

  // The drag ended: drop the pending timer and leave one snapshot holding the
  // final state - either the first one recorded now, or the mid-drag one
  // refreshed. Never pushes a second snapshot for the same drag.
  function endClipMove() {
    const recorded = moveRecorded;
    const pending = movePending;
    cancelMove();
    if (recorded) replaceMove();
    else if (pending) record();
  }

  // An undo/redo/new project cancels a snapshot still waiting on that timer.
  function cancelMove() {
    if (moveTimer !== undefined) clearTimeout(moveTimer);
    moveTimer = undefined;
    movePending = false;
    moveRecorded = false;
    if (volTimer !== undefined) clearTimeout(volTimer);
    volTimer = undefined;
    volPending = false;
  }

  function flag(id: string, f: 'mute' | 'solo') {
    if (!project) return;
    const t = project.tracks.find((x) => x.id === id);
    if (t) {
      t[f] = !t[f];
      dirty = true;
      record();
    }
  }

  function setTrackVolumeLive(trackId: string, vol: number) {
    if (!project || !canWrite || !Number.isFinite(vol)) return;
    const t = project.tracks.find((x) => x.id === trackId);
    if (!t) return;
    const v = clamp(Math.round(vol * 100) / 100, 0, 4);
    if (v === t.volume) return;
    t.volume = v;
    if (selected === trackId) trackVolumeDraft = v;
    dirty = true;
    touch();
    volPending = true;
    if (volTimer !== undefined) clearTimeout(volTimer);
    volTimer = setTimeout(() => {
      volTimer = undefined;
      if (!volPending) return;
      volPending = false;
      record();
    }, 300);
  }

  // The selected track's own edits, one undo snapshot each: a name, a volume,
  // the track order (the order of `tracks` is the layer order the renderer
  // composites in) or the track and every clip it carried.

  // Rename in the document only: the track's name is local to the project, so
  // nothing is posted and no request flag is needed.
  function renameTrack() {
    if (!project || !selectedTrack || !canWrite) return;
    const name = trackNameDraft.trim();
    if (!name || name.length > 120) return;
    if (name === selectedTrack.name) return;
    selectedTrack.name = name;
    trackNameDraft = name;
    dirty = true;
    record();
  }

  // Volume is 0..4, 1 being unity. A value that is not a number leaves the
  // track alone and puts the real volume back in the field, and a clamped one
  // is written back too, so the draft never shows a lie.
  function setTrackVolume() {
    if (!project || !selectedTrack || !canWrite) return;
    const n = Number(trackVolumeDraft);
    if (!Number.isFinite(n)) {
      trackVolumeDraft = selectedTrack.volume;
      return;
    }
    const v = Math.min(4, Math.max(0, n));
    if (v === selectedTrack.volume) {
      trackVolumeDraft = v;
      return;
    }
    selectedTrack.volume = v;
    trackVolumeDraft = v;
    dirty = true;
    record();
  }

  // Swap the track with its neighbour above or below. The clips keep their
  // places, so only what covers what changes.
  function moveTrack(dir: -1 | 1) {
    if (!project || !selectedTrack || !canWrite) return;
    const i = project.tracks.findIndex((t) => t.id === selectedTrack.id);
    const to = i + dir;
    if (i < 0 || to < 0 || to >= project.tracks.length) return;
    const other = project.tracks[to];
    project.tracks[to] = project.tracks[i];
    project.tracks[i] = other;
    dirty = true;
    record();
  }

  // Deleting a track drops its clips too, which no undo can bring back once
  // the save has posted it, so the visitor has to confirm the loss.
  function deleteTrack() {
    if (!project || !selectedTrack || !canWrite) return;
    const n = selectedTrack.clips.length;
    const name = selectedTrack.name || selectedTrack.id;
    const sure = n > 0 ? confirm(`Delete ${name} and its ${n} clip(s)?`) : confirm(`Delete ${name}?`);
    if (!sure) return;
    const i = project.tracks.findIndex((t) => t.id === selectedTrack.id);
    if (i < 0) return;
    const removedId = selectedTrack.id;
    project.tracks.splice(i, 1);
    if (selectedClip && selectedClip.track === removedId) selectedClip = null;
    selectedClips = selectedClips.filter((k) => !k.startsWith(`${removedId}:`));
    selected = null;
    dirty = true;
    record();
  }

  function touch() {
    editSeq += 1;
    editTick += 1;
  }

  // Mirror the history edges into reactive flags so the toolbar can react.
  function syncHistory() {
    undoable = history?.canUndo() ?? false;
    redoable = history?.canRedo() ?? false;
  }

  // Record the current project as the newest undoable state.
  function record() {
    if (!project) return;
    history?.apply($state.snapshot(project) as Project);
    syncHistory();
    touch();
  }

  function undo() {
    if (!project || !history) return;
    cancelMove();
    const p = history.undo();
    if (!p) return;
    project = p;
    dirty = true;
    syncHistory();
    touch();
  }

  function redo() {
    if (!project || !history) return;
    cancelMove();
    const p = history.redo();
    if (!p) return;
    project = p;
    dirty = true;
    syncHistory();
    touch();
  }

  // Global Studio NLE keyboard shortcuts while a project is open.
  // Ctrl+S works even inside input fields; all other shortcuts ignore inputs.
  $effect(() => {
    if (!project) return;
    function onKey(e: KeyboardEvent) {
      if (!project || !history || e.isComposing) return;
      const key = e.key.toLowerCase();
      const mod = e.ctrlKey || e.metaKey;
      if (mod && key === 's') {
        e.preventDefault();
        if (canWrite && dirty && !saving) void saveProject();
        return;
      }
      const t = e.target as HTMLElement | null;
      const tag = t?.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || t?.isContentEditable) return;

      if (!mod && !e.altKey) {
        if (e.code === 'Space' || e.key === ' ') {
          e.preventDefault();
          playing = !playing;
          return;
        }
        if (key === 's') {
          if (canWrite && selection) {
            e.preventDefault();
            splitClip();
          }
          return;
        }
        if (key === 'delete' || key === 'backspace') {
          if (canWrite && (selectedClip || selectedClips.length > 0)) {
            e.preventDefault();
            deleteSelectedClips(e.shiftKey);
          }
          return;
        }
        if (key === 'arrowleft' || key === 'arrowright') {
          e.preventDefault();
          const step = e.shiftKey ? 1 / (project.fps > 0 ? project.fps : 30) : 0.1;
          const delta = key === 'arrowleft' ? -step : step;
          playhead = clamp(round6(playhead + delta), 0, duration);
          return;
        }
        return;
      }

      if (!mod) return;
      if (key === 'arrowup' || key === 'arrowdown') {
        const to = key === 'arrowup' ? upTrack : downTrack;
        if (!to) return;
        e.preventDefault();
        moveSelectedTo(to.id);
      } else if (key === 'z' && !e.shiftKey) {
        e.preventDefault();
        undo();
      } else if ((key === 'z' && e.shiftKey) || key === 'y') {
        e.preventDefault();
        redo();
      } else if (key === 'd') {
        if (canWrite && selection) {
          e.preventDefault();
          duplicateClip();
        }
      } else if (key === 'a') {
        if (selectedTrack) {
          e.preventDefault();
          selectAllOnTrack();
        }
      } else if (key === 'c') {
        const hasTextSel = Boolean(window.getSelection()?.toString());
        if (selection && !hasTextSel) {
          e.preventDefault();
          copyEffectsFromSelection();
        }
      } else if (key === 'v') {
        const hasTextSel = Boolean(window.getSelection()?.toString());
        if (canWrite && selection && copiedEffects !== null && !hasTextSel) {
          e.preventDefault();
          pasteEffectsToSelection();
        }
      }
    }
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  // Warn before closing or reloading the tab with unsaved changes.
  $effect(() => {
    if (!project || !dirty || !canWrite) return;
    function onBeforeUnload(e: BeforeUnloadEvent) {
      e.preventDefault();
    }
    window.addEventListener('beforeunload', onBeforeUnload);
    return () => window.removeEventListener('beforeunload', onBeforeUnload);
  });

  // Warn before client-side navigation away from unsaved edits.
  beforeNavigate(({ to, type, cancel }) => {
    if (!project || !dirty || !canWrite || type === 'leave') return;
    const nextId = to?.url ? Number(to.url.searchParams.get('project')) : NaN;
    if (to?.url.pathname === '/studio' && Number.isInteger(nextId) && nextId === projectId) return;
    if (!confirm('You have unsaved changes. Leave without saving?')) cancel();
  });

  // Debounced autosave when enabled: waits 2.5 s after the latest edit (or
  // settled drag) and does not retry-storm on the same failed edit sequence.
  $effect(() => {
    if (!$autosave || !dirty || !project || !stored || !canWrite || saving || projectBusy) return;
    const seq = editTick;
    if (editSeq === autosaveFailedSeq) return;
    const t = setTimeout(() => {
      if (!movePending && !volPending && dirty && !saving && editSeq === seq) {
        void saveProject({ quiet: true });
      }
    }, 2500);
    return () => clearTimeout(t);
  });

  // Exclude non-visual fields (`project.name`, `track.name`, `clip.label`) so
  // renaming never wipes the 8s preview cache.
  function renderFingerprint(p: Project): string {
    return JSON.stringify({
      corpus: p.corpus,
      fps: p.fps,
      width: p.width,
      height: p.height,
      captions: p.captions,
      generator: p.generator,
      tracks: p.tracks.map((t) => ({
        id: t.id,
        kind: t.kind,
        mute: t.mute,
        solo: t.solo,
        volume: t.volume,
        part: t.part,
        generated: t.generated,
        clips: t.clips.map((c) => ({
          id: c.id,
          start: c.start,
          duration: c.duration,
          source: c.source,
          effects: c.effects,
          place: c.place,
          caption: c.caption,
          note: c.note
        }))
      }))
    });
  }

  // What the preview windows are made of: changes only when render-visible
  // fields or mixer state change.
  const version = $derived(project && stored ? `${stored.id}:${renderFingerprint(project)}` : '');

  const loader = $derived.by(() => {
    const p = project;
    const s = stored;
    void editTick;
    if (!p || !s) return null;
    const useInline = dirty && s.access === 'owner';
    const snap = useInline ? ($state.snapshot(p) as Project) : undefined;
    const mix = !useInline && dirty ? mixOf(p) : undefined;
    return async (start: number, length: number, signal: AbortSignal): Promise<Blob> => {
      const r = useInline
        ? await api.preview({ project: snap, start, duration: length }, signal)
        : await api.preview({ project_id: s.id, start, duration: length, tracks: mix }, signal);
      lastPreview = describe(r.info);
      return r.blob;
    };
  });

  function describe(i: PreviewInfo): string {
    return `last window ${(i.ms / 1000).toFixed(2)} s${i.cache === 'hit' ? ' (cached)' : ''}`;
  }

  async function saveProject(opts?: { quiet?: boolean }) {
    if (!project || !stored || saving) return;
    const saveId = stored.id;
    const seqAtStart = editSeq;
    saving = true;
    if (!opts?.quiet) {
      note = '';
      noteIsError = false;
    }
    try {
      const r = await api.projects.update(saveId, { project: $state.snapshot(project) as Project, revision: stored.revision });
      if (stored?.id !== saveId) return;
      stored = r;
      if (editSeq === seqAtStart) {
        project = r.project;
        dirty = false;
        note = opts?.quiet ? 'autosaved' : 'saved';
        noteIsError = false;
      } else {
        note = 'saved earlier edits';
        noteIsError = false;
      }
      autosaveFailedSeq = -1;
    } catch (e) {
      autosaveFailedSeq = seqAtStart;
      note = errorText(e);
      noteIsError = true;
    } finally {
      saving = false;
    }
  }

  // Rename in place: the subbar swaps the name for a field the visitor types, so
  // the new name can be checked before it is posted, and cancel leaves the
  // project untouched.
  function startRename() {
    renaming = true;
    renameValue = project?.name ?? '';
  }

  function cancelRename() {
    renaming = false;
  }

  async function saveRename(e: SubmitEvent) {
    e.preventDefault();
    const name = renameValue.trim();
    if (!stored || !name || projectBusy) return;
    projectBusy = true;
    note = '';
    noteIsError = false;
    try {
      const r = await api.projects.update(stored.id, { name, revision: stored.revision });
      stored = r;
      project = r.project;
      renaming = false;
      note = 'renamed';
      refreshRecent();
    } catch (err) {
      note = errorText(err);
      noteIsError = true;
    } finally {
      projectBusy = false;
    }
  }

  // Delete the whole project, which no undo can bring back: it asks for
  // confirmation and then leaves the page, whose project no longer exists.
  async function deleteProject() {
    if (!stored || !project) return;
    if (!confirm(`Delete "${project.name}"? This cannot be undone.`)) return;
    projectBusy = true;
    note = '';
    noteIsError = false;
    try {
      await api.projects.remove(stored.id);
      dirty = false;
      refreshRecent();
      await goto('/studio');
    } catch (err) {
      note = errorText(err);
      noteIsError = true;
    } finally {
      projectBusy = false;
    }
  }

  // Full-quality render as a job.
  let renderJob = $state<string | null>(null);
  let renderState = $state('');
  // A render this job is still running: it can be cancelled and no other may
  // start until it ends.
  let renderActive = $state(false);
  // The export dialog over the finished job, opened by the subbar's export.
  let exporting = $state(false);
  async function renderVideo() {
    if (!stored) return;
    if (saving) {
      note = 'save in progress — try again in a moment';
      noteIsError = false;
      return;
    }
    note = '';
    noteIsError = false;
    exporting = false;
    try {
      if (dirty) {
        await saveProject();
        if (dirty) return;
      }
      const r = await api.projects.render(stored.id);
      renderJob = r.job_id;
      renderState = 'queued';
      renderActive = true;
      subscribeTopic(`job:${r.job_id}`);
    } catch (e) {
      renderActive = false;
      note = errorText(e);
      noteIsError = true;
    }
  }

  // Stop the render in flight. Cancelling a finished job deletes its video, so
  // this is only offered while one runs.
  async function cancelRender() {
    const id = renderJob;
    if (!id) return;
    try {
      await api.jobs.cancel(id);
      renderState = 'cancelled';
      renderActive = false;
    } catch (e) {
      note = errorText(e);
      noteIsError = true;
    }
  }

  $effect(() => {
    const id = renderJob;
    const ev = id ? $jobEvents[id] : undefined;
    if (!id || !ev) return;
    renderActive = ev.state !== 'done' && ev.state !== 'failed' && ev.state !== 'cancelled';
    renderState = ev.state === 'running' ? `${ev.message ?? 'rendering'} ${Math.round(ev.progress * 100)}%` : ev.state;
  });

  const summary = $derived.by(() => {
    if (!stored) return '';
    const bits = [stored.kind === 'song' ? 'song' : 'sequence', `${stored.clips} clips`, `${stored.duration.toFixed(1)} s`];
    if (stored.access !== 'owner') bits.push(`${stored.access} access, by ${stored.owner_name}`);
    return bits.join(' · ');
  });
</script>

<svelte:head><title>{project ? `${project.name} · studio` : 'studio'} · YTP Machine</title></svelte:head>

<TopBar />

<div class="subbar studio-subbar">
  <span class="title">studio</span>
  {#if $can('project.read') && (recent.length > 0 || stored)}
    <select
      class="project-switcher"
      aria-label="Switch project"
      value={projectId ? String(projectId) : ''}
      onchange={(e) => {
        const next = Number(e.currentTarget.value);
        if (Number.isInteger(next) && next > 0 && next !== projectId) void goto(`/studio?project=${next}`);
      }}
    >
      {#if !projectId}
        <option value="">open project…</option>
      {/if}
      {#if stored && !recent.some((p) => p.id === stored!.id)}
        <option value={String(stored.id)}>{project?.name ?? stored.name}</option>
      {/if}
      {#each recent as p (p.id)}
        <option value={String(p.id)}>{p.name}</option>
      {/each}
    </select>
  {/if}
  {#if project && $can('project.write')}
    <button type="button" title="Create a new project" onclick={() => void goto('/studio')}>+ New</button>
  {/if}
  {#if project}
    {#if renaming && canWrite}
      <form class="rename" onsubmit={saveRename}>
        <input type="text" bind:value={renameValue} maxlength="120" placeholder="new name"
               aria-label="New project name" disabled={projectBusy} />
        <button type="submit" disabled={projectBusy || !renameValue.trim()}
                title="Save the new project name">{projectBusy ? 'renaming…' : 'save name'}</button>
        <button type="button" title="Keep the current name" onclick={cancelRename}>cancel</button>
      </form>
    {:else}
      <b class="name">{project.name}</b>
    {/if}
    <span class="meta">{summary}</span>
    {#if canWrite && !renaming}<button type="button" title="Rename this project" onclick={startRename}>rename</button>{/if}
    {#if stored?.access === 'owner' && canWrite}<button type="button" class="danger" disabled={projectBusy} title="Delete this project" onclick={deleteProject}>delete</button>{/if}
  {:else}
    <span class="meta">no project open</span>
  {/if}
  <span class="grow"></span>
  {#if lastPreview}<span class="meta">{lastPreview}</span>{/if}
  {#if note}<span class="note" class:err={noteIsError}>{note}</span>{/if}
  {#if renderJob}
    <span class="meta">render: {renderState}</span>
    {#if renderActive}<button type="button" title="Cancel the render in flight" onclick={cancelRender}>cancel</button>{/if}
    {#if renderState === 'done'}
      <a class="btn" href={api.jobs.resultUrl(renderJob)} download>download</a>
      <button type="button" title="Re-encode this video with another preset" onclick={() => (exporting = true)}>export</button>
    {/if}
  {/if}
  {#if project && canWrite}<button type="button" disabled={!undoable} title="Undo (Ctrl+Z)" onclick={undo}>undo</button>{/if}
  {#if project && canWrite}<button type="button" disabled={!redoable} title="Redo (Ctrl+Shift+Z)" onclick={redo}>redo</button>{/if}
  {#if project && canWrite}<button type="button" class:on={$autosave} aria-pressed={$autosave} title="Automatically save changes after a pause" onclick={() => ($autosave = !$autosave)}>autosave: {$autosave ? 'on' : 'off'}</button>{/if}
  {#if project && canWrite}<button type="button" disabled={!dirty || saving} title="Save project (Ctrl+S)" onclick={() => saveProject()}>{saving ? 'saving…' : 'save'}</button>{/if}
  {#if stored && stored.access === 'owner' && $can('project.share')}<button type="button" onclick={() => (sharing = true)}>share</button>{/if}
  {#if project && $can('export.render')}<button type="button" class="primary" disabled={renderActive} onclick={renderVideo}>render video</button>{/if}
</div>

<div class="studio">
  {#if loadError}
    <p class="warn" role="alert">{loadError}</p>
  {/if}

  {#if project}
    {#snippet trackControls()}
      {#if canWrite}
        <div class="track-row">
          <label class="timing">name
            <input type="text" class="track-name-input" maxlength="120" bind:value={trackNameDraft} aria-label="Track name"
                   onblur={renameTrack}
                   onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); renameTrack(); } }} />
            <button type="button" title="Rename this track" onclick={renameTrack}>set</button>
          </label>
          <label class="timing">volume
            <input type="number" class="track-vol-input" min="0" max="4" step="0.05" bind:value={trackVolumeDraft} aria-label="Track volume"
                   onblur={setTrackVolume}
                   onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); setTrackVolume(); } }} />
            <button type="button" title="Set this track's volume" onclick={setTrackVolume}>set</button>
          </label>
          <span class="btn-pair" role="group" aria-label="Reorder track">
            <button type="button" title="Move track up" onclick={() => moveTrack(-1)}>↑</button>
            <button type="button" title="Move track down" onclick={() => moveTrack(1)}>↓</button>
          </span>
          <span class="grow"></span>
          <button type="button" class="danger" title="Delete this track and its clips"
                  onclick={deleteTrack}>delete track</button>
        </div>
      {:else}
        <p class="meta">read-only</p>
      {/if}
    {/snippet}

    <div class="nle">
      <div class="nle-preview">
        <PreviewPane
          bind:playhead
          bind:playing
          {duration}
          load={loader}
          {version}
          width={project.width}
          height={project.height}
          fps={project.fps}
          {pipPlace}
          {pipEditable}
          onpipchange={setPlace}
        />
      </div>

      <aside class="card nle-side" aria-label="Studio panel">
        <div class="side-tabs" role="tablist" aria-label="Right panel tabs">
          <button
            type="button"
            role="tab"
            class:active={sideTab === 'inspector'}
            aria-selected={sideTab === 'inspector'}
            onclick={() => (sideTab = 'inspector')}
          >Inspector</button>
          <button
            type="button"
            role="tab"
            class:active={sideTab === 'say'}
            aria-selected={sideTab === 'say'}
            onclick={() => (sideTab = 'say')}
          >Say</button>
          <button
            type="button"
            role="tab"
            class:active={sideTab === 'ytpmv'}
            aria-selected={sideTab === 'ytpmv'}
            onclick={() => (sideTab = 'ytpmv')}
          >YTPMV</button>
          <button
            type="button"
            role="tab"
            class:active={sideTab === 'media'}
            aria-selected={sideTab === 'media'}
            onclick={() => (sideTab = 'media')}
          >Media</button>
        </div>

        <div class="side-body">
          {#if sideTab === 'inspector'}
            <div class="inspector">
              {#if selection}
                <div class="inspector-head">
                  <div class="inspector-title">
                    <span class="section-label">clip</span>
                    <b class="inspector-name">{clipLabel(selection)}</b>
                    {#if selectedTrack}
                      <span class="track-pill">{selectedTrack.name || selectedTrack.id}</span>
                    {/if}
                  </div>
                  <div class="inspector-actions">
                    <button type="button" disabled={!canWrite || !splitCheck.ok}
                            title={splitCheck.ok ? 'Split this clip at the playhead (S)' : splitCheck.reason}
                            onclick={splitClip}>Split</button>
                    <button type="button" disabled={!canWrite} title="Duplicate clip (Ctrl+D)"
                            onclick={duplicateClip}>Duplicate</button>
                    <button type="button" class="danger" disabled={!canWrite} title="Ripple delete clip and close gap (Shift+Del)"
                            onclick={() => { if (selectedClip) rippleDeleteClip(selectedClip.track, selectedClip.clip); }}>Ripple del</button>
                    <button type="button" class="danger" disabled={!canWrite} title="Delete clip (Del)"
                            onclick={deleteClip}>Delete</button>
                  </div>
                </div>

                <div class="inspector-timing">
                  <label class="timing">start
                    <input type="number" min="0" step="0.01" bind:value={startDraft} disabled={!canWrite}
                           onblur={() => applyTiming('start', String(startDraft))}
                           onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); applyTiming('start', String(startDraft)); } }}
                           aria-label="Clip start, seconds" />
                  </label>
                  <label class="timing">length
                    <input type="number" min="0" step="0.01" bind:value={durationDraft} disabled={!canWrite}
                           onblur={() => applyTiming('duration', String(durationDraft))}
                           onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); applyTiming('duration', String(durationDraft)); } }}
                           aria-label="Clip length, seconds" />
                  </label>
                  {#if upTrack || downTrack}
                    <span class="btn-pair" role="group" aria-label="Move clip between tracks">
                      <button type="button" disabled={!canWrite || !upTrack}
                              title={upTrack ? `Move to ${upTrack.name} (Ctrl+↑)` : 'No compatible track above'}
                              onclick={() => { const t = upTrack; if (t) moveSelectedTo(t.id); }}>↑</button>
                      <button type="button" disabled={!canWrite || !downTrack}
                              title={downTrack ? `Move to ${downTrack.name} (Ctrl+↓)` : 'No compatible track below'}
                              onclick={() => { const t = downTrack; if (t) moveSelectedTo(t.id); }}>↓</button>
                    </span>
                  {/if}
                </div>

                <div class="inspector-effects">
                  <EffectsPanel
                    clip={selection}
                    editable={canWrite}
                    trackGenerated={selectedTrack?.generated ?? false}
                    corpora={$corpora.map((c) => c.name)}
                    projectCorpus={project.corpus}
                    captionsOn={project.captions}
                    mediaAsset={selectedMediaAsset}
                    canPasteEffects={copiedEffects !== null}
                    onchange={setEffects}
                    onplace={setPlace}
                    ongenerated={setGenerated}
                    onlabel={setLabel}
                    oncaption={setCaption}
                    onsourcespan={setSourceSpan}
                    onnote={setClipNote}
                    oncopyeffects={(fx) => {
                      copiedEffects = structuredClone($state.snapshot(fx)) as Effect[];
                      note = `copied ${copiedEffects.length} effect${copiedEffects.length === 1 ? '' : 's'}`;
                      noteIsError = false;
                    }}
                    onpasteeffects={pasteEffectsToSelection}
                  />
                </div>

                {#if selectedTrack}
                  <details class="track-settings">
                    <summary>
                      <span>Track settings</span>
                      <span class="meta">{selectedTrack.name || selectedTrack.id} · {selectedTrack.kind}</span>
                    </summary>
                    {@render trackControls()}
                  </details>
                {/if}
              {:else if selectedTrack}
                <div class="inspector-head">
                  <div class="inspector-title">
                    <span class="section-label">track</span>
                    <b class="inspector-name">{selectedTrack.name || selectedTrack.id}</b>
                    <span class="track-pill">{selectedTrack.kind}</span>
                  </div>
                </div>
                {@render trackControls()}
              {:else}
                <p class="inspector-empty">Click any clip on the timeline to edit effects &amp; timing, or switch to Say / YTPMV / Media tabs to add clips.</p>
              {/if}
            </div>
          {:else if sideTab === 'say'}
            <div class="side-dock-wrap">
              <StudioDock
                mode="say"
                {project}
                {canWrite}
                {playhead}
                onInsertPlan={insertPlannedProject}
                onAddGenerated={addGeneratedFromDock}
                onInsertMedia={insertMediaFromDock}
              />
            </div>
          {:else if sideTab === 'ytpmv'}
            <div class="side-dock-wrap">
              <StudioDock
                mode="ytpmv"
                {project}
                {canWrite}
                {playhead}
                onInsertPlan={insertPlannedProject}
                onAddGenerated={addGeneratedFromDock}
                onInsertMedia={insertMediaFromDock}
              />
            </div>
          {:else}
            <div class="media-tab">
              <div class="media-tab-bar">
                <div class="seg" role="group" aria-label="Media insert position">
                  <button
                    type="button"
                    class:on={mediaInsertMode === 'playhead'}
                    aria-pressed={mediaInsertMode === 'playhead'}
                    onclick={() => (mediaInsertMode = 'playhead')}
                  >at playhead</button>
                  <button
                    type="button"
                    class:on={mediaInsertMode === 'end'}
                    aria-pressed={mediaInsertMode === 'end'}
                    onclick={() => (mediaInsertMode = 'end')}
                  >at end</button>
                </div>
                {#if canWrite && $can('media.install')}
                  <label class="upload-pill" class:disabled={mediaUploading}>
                    <input
                      type="file"
                      accept="video/*,audio/*"
                      multiple
                      disabled={mediaUploading}
                      onchange={onMediaTabUpload}
                    />
                    <span>{mediaUploading ? 'uploading…' : '+ upload'}</span>
                  </label>
                {/if}
              </div>

              {#if !$can('media.install')}
                <p class="inspector-empty">Requires <code>media.install</code> permission to browse or upload media.</p>
              {:else if mediaAssets.length === 0}
                <p class="inspector-empty">No media uploaded yet. Upload a video or audio file above, or drag files directly onto any timeline track.</p>
              {:else}
                <ul class="media-list">
                  {#each mediaAssets as asset (asset.id)}
                    <li class="media-item">
                      {#if asset.kind !== 'audio'}
                        <img class="media-thumb" src={api.media.thumbUrl(asset.id)} alt="" loading="lazy" />
                      {:else}
                        <span class="media-thumb media-audio-badge" aria-hidden="true">♪</span>
                      {/if}
                      <div class="media-info">
                        <span class="media-name" title={asset.name}>{asset.name}</span>
                        <span class="meta">
                          {asset.duration !== undefined ? `${asset.duration.toFixed(1)}s` : '?'}
                          {#if asset.width && asset.height} · {asset.width}×{asset.height}{/if}
                        </span>
                      </div>
                      <button
                        type="button"
                        class="media-add-btn"
                        disabled={!canWrite}
                        title={`Insert "${asset.name}" ${mediaInsertMode === 'playhead' ? 'at playhead' : 'at end'}`}
                        onclick={() => addMediaFromTab(asset)}
                      >+ add</button>
                    </li>
                  {/each}
                </ul>
              {/if}
            </div>
          {/if}
        </div>
      </aside>

      <div class="nle-bottom">
        <div class="tl">
          <div class="tl-tools">
            <span class="section-label">timeline</span>
            <span class="tl-sep" aria-hidden="true"></span>
            {#if canWrite}
              <span class="add">
                <button type="button" disabled={tooManyTracks} title="Add video track" onclick={() => addTrack('video')}>+ video</button>
                <button type="button" disabled={tooManyTracks} title="Add voice track" onclick={() => addTrack('voice')}>+ voice</button>
                <button type="button" disabled={tooManyTracks} title="Add music track" onclick={() => addTrack('audio')}>+ music</button>
              </span>
            {:else}
              <span class="meta">read-only</span>
            {/if}
            <span class="tl-sep" aria-hidden="true"></span>
            <span class="add">
              <button type="button" disabled={!canWrite || !selectedTrack || !$can('media.install')}
                      title={!$can('media.install') ? 'Requires media.install permission' : !canWrite ? 'Read-only access' : selectedTrack ? 'Add an uploaded video or audio clip to the selected track' : 'Select a track first'}
                      onclick={() => (pickingMedia = true)}>+ media</button>
              {#if selectedTrack?.generated}
                <span class="tl-sep" aria-hidden="true"></span>
                <span class="note-add">
                  <label class="timing">pitch
                    <input type="number" min="0" max="127" step="1" bind:value={notePitchDraft}
                           disabled={!canWrite} aria-label="New note MIDI pitch" />
                  </label>
                  <span class="note-badge">{midiNoteName(Number(notePitchDraft))}</span>
                  <label class="timing">len
                    <input type="number" min="0.05" step="0.05" bind:value={noteDurationDraft}
                           disabled={!canWrite} aria-label="New note duration, seconds" />
                  </label>
                  <button type="button" disabled={!canWrite}
                          title={canWrite ? 'Add a note clip at the playhead on this YTPMV track' : 'Read-only access'}
                          onclick={addNoteClip}>+ note</button>
                </span>
              {/if}
              {#if addNote}<span class="note" role="status">{addNote}</span>{/if}
            </span>
            <span class="grow"></span>
            {#if selectedClips.length > 1}
              <span class="meta">{selectedClips.length} selected</span>
            {/if}
            <button type="button" class:on={project.captions} aria-pressed={project.captions}
                    disabled={!canWrite} title="Burn clip captions into renders and previews"
                    onclick={toggleCaptions}>captions: {project.captions ? 'on' : 'off'}</button>
          </div>
          <Timeline
            {tracks}
            {duration}
            {selected}
            selectedClip={selectedClip?.clip ?? null}
            {selectedClips}
            bind:playhead
            {playing}
            {trackVolumes}
            canPasteFx={copiedEffects !== null}
            onselect={(id) => {
              selected = id;
              if (selectedClip && selectedClip.track !== id) selectedClip = null;
              selectedClips = [];
            }}
            onselectclip={selectClip}
            onclipmove={canWrite ? moveClip : undefined}
            onclipmoveend={canWrite ? endClipMove : undefined}
            onclipretrack={canWrite ? retrackClip : undefined}
            onflag={flag}
            onvolumechange={canWrite ? setTrackVolumeLive : undefined}
            onclipaction={handleClipAction}
            onfiledrop={canWrite && $can('media.install') ? handleFileDrop : undefined}
            empty="Add a track to begin."
          />
        </div>
      </div>
    </div>
  {:else if !loading && !loadError}
    <div class="start">
      <section class="card start-card">
        <div class="section-label">new project</div>
        <form onsubmit={createProject}>
          <label>name
            <input type="text" bind:value={newName} maxlength="120" placeholder="untitled" disabled={creating} />
          </label>
          <label>size
            <select bind:value={newSize} disabled={creating}>
              <option value="480">480p · 640 × 480</option>
              <option value="720">720p · 1280 × 720</option>
              <option value="1080">1080p · 1920 × 1080</option>
            </select>
          </label>
          <p class="hint">voice: {$selectedVoice || 'none installed'} · 30 fps · starts with one video and one voice track</p>
          {#if createError}<p class="warn" role="alert">{createError}</p>{/if}
          <div><button type="submit" class="primary" disabled={creating}>{creating ? 'creating…' : 'create project'}</button></div>
        </form>
      </section>

      <div class="start-side">
        <StartPrompt />

        {#if recent.length}
          <section class="card recent">
            <div class="section-label">your projects</div>
            <ul>
              {#each recent as p (p.id)}
                <li>
                  <button type="button" class="link" onclick={() => goto(`/studio?project=${p.id}`)}>{p.name}</button>
                  <span class="meta">{p.kind} · {p.clips} clips · {p.duration.toFixed(1)} s{p.access !== 'owner' ? ` · ${p.access} by ${p.owner_name}` : ''}</span>
                </li>
              {/each}
            </ul>
          </section>
        {/if}
      </div>
    </div>
  {/if}

  {#if sharing && stored}
    <ShareDialog projectId={stored.id} onclose={() => (sharing = false)} />
  {/if}

  {#if pickingMedia && selectedTrack}
    {@const r = roomAt(selectedTrack.clips, Math.max(0, playhead))}
    <MediaPickerDialog
      trackKind={selectedTrack.kind}
      trackName={selectedTrack.name || selectedTrack.id}
      hasRoomAtPlayhead={r !== null && r >= MIN_CLIP}
      {playhead}
      onpick={addMediaClip}
      onloaded={(l) => (mediaAssets = l)}
      onclose={() => (pickingMedia = false)}
    />
  {/if}

  {#if exporting && renderJob}
    <ExportDialog job_id={renderJob} onclose={() => (exporting = false)} />
  {/if}
</div>

<style>
  button.on { color: var(--yellow); border-color: var(--yellow); }
  .studio-subbar { position: sticky; top: 0; z-index: 20; background: var(--bg); }
  .project-switcher { font-size: .74rem; padding: .2rem 1.4rem .2rem .45rem; max-width: 13rem; }
  .subbar .name { font-size: .8rem; font-weight: 500; }
  .rename { display: inline-flex; align-items: center; gap: .3rem; }
  .rename input { max-width: 14rem; }
  .rename button { font-size: .72rem; padding: .22rem .55rem; }
  .meta { color: var(--dim); font-size: .7rem; }
  .note { color: var(--amber); font-size: .74rem; }
  .note.err { color: var(--red); }
  .warn { color: var(--red); font-size: .78rem; margin: 0; }
  .studio { width: min(1720px, 100% - 1.5rem); margin: .75rem auto 2rem; display: flex; flex-direction: column; gap: .75rem; }

  /* Fixed-viewport NLE layout: Preview + Tabbed Side Panel on top, Timeline full width below. */
  .nle {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 390px;
    grid-template-areas:
      "preview side"
      "timeline timeline";
    gap: .75rem;
    align-items: start;
  }
  .nle-preview { grid-area: preview; min-width: 0; }
  .nle-side {
    grid-area: side;
    min-width: 0;
    max-height: clamp(360px, 54vh, 620px);
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    padding: 0;
  }
  .nle-bottom { grid-area: timeline; min-width: 0; }
  @media (max-width: 1080px) {
    .nle {
      grid-template-columns: minmax(0, 1fr);
      grid-template-areas:
        "preview"
        "timeline"
        "side";
    }
    .nle-side { max-height: none; overflow-y: visible; }
  }

  .side-tabs {
    position: sticky;
    top: 0;
    z-index: 4;
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 2px;
    padding: .35rem .45rem;
    background: var(--surface);
    border-bottom: 1px solid var(--line);
  }
  .side-tabs button {
    font-size: .72rem;
    padding: .28rem .4rem;
    border: 1px solid transparent;
    border-radius: 6px;
    background: transparent;
    color: var(--muted);
  }
  .side-tabs button:hover:not(.active) { color: var(--text); background: var(--raised); }
  .side-tabs button.active {
    color: var(--yellow);
    background: rgba(255, 229, 0, .1);
    border-color: rgba(255, 229, 0, .38);
  }
  .side-body { padding: .65rem .75rem; min-width: 0; }
  .side-dock-wrap :global(.card) { background: none; border: 0; box-shadow: none; padding: 0; }

  .media-tab { display: flex; flex-direction: column; gap: .6rem; }
  .media-tab-bar { display: flex; align-items: center; justify-content: space-between; gap: .5rem; flex-wrap: wrap; }
  .seg { display: inline-flex; gap: 2px; padding: 2px; background: var(--bg); border: 1px solid var(--line); border-radius: 8px; }
  .seg button { font-size: .68rem; padding: .18rem .48rem; border: 1px solid transparent; border-radius: 6px; background: transparent; color: var(--muted); }
  .seg button:hover:not(.on) { color: var(--text); background: var(--surface); }
  .seg button.on { color: var(--yellow); background: rgba(255, 229, 0, .1); border-color: rgba(255, 229, 0, .4); }
  .upload-pill {
    position: relative;
    display: inline-flex;
    align-items: center;
    cursor: pointer;
    background: var(--raised);
    border: 1px solid var(--line-2);
    border-radius: 8px;
    padding: .22rem .55rem;
    font-size: .72rem;
    color: var(--text);
  }
  .upload-pill:hover:not(.disabled) { border-color: #4a4a52; background: #222226; }
  .upload-pill.disabled { opacity: .45; cursor: default; }
  .upload-pill input { position: absolute; inset: 0; opacity: 0; width: 100%; height: 100%; cursor: pointer; }
  .media-list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: .4rem; }
  .media-item {
    display: flex;
    align-items: center;
    gap: .5rem;
    padding: .35rem .45rem;
    background: var(--bg);
    border: 1px solid var(--line);
    border-radius: 8px;
  }
  .media-thumb {
    width: 48px;
    height: 32px;
    object-fit: cover;
    border-radius: 4px;
    background: #000;
    flex: none;
  }
  .media-audio-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: var(--raised);
    color: var(--yellow);
    font-size: .9rem;
  }
  .media-info { min-width: 0; flex: 1; display: flex; flex-direction: column; gap: .1rem; }
  .media-name { font-size: .74rem; color: var(--text); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .media-add-btn { font-size: .7rem; padding: .2rem .5rem; flex: none; }

  .start { display: grid; grid-template-columns: minmax(0, 1.15fr) minmax(0, 1fr); gap: 1rem; align-items: start; }
  .start-side { display: flex; flex-direction: column; gap: 1rem; }
  .start-card { padding: 1rem; display: flex; flex-direction: column; gap: .75rem; }
  .start-card form { display: flex; flex-direction: column; gap: .6rem; }
  .start-card label { display: flex; flex-direction: column; gap: .25rem; color: var(--muted); font-size: .72rem; }
  .start-card input, .start-card select { max-width: 24rem; }
  .start-card .hint { margin: 0; color: var(--dim); font-size: .72rem; }
  @media (max-width: 900px) { .start { grid-template-columns: minmax(0, 1fr); } }
  .recent { padding: .75rem 1rem; }
  .recent ul { list-style: none; margin: .4rem 0 0; padding: 0; display: flex; flex-direction: column; gap: .3rem; }
  .recent li { display: flex; gap: .8rem; align-items: baseline; }
  .link { background: none; border: 0; color: var(--blue); padding: 0; cursor: pointer; font-size: .8rem; }

  .tl-tools { display: flex; align-items: center; gap: .4rem .55rem; flex-wrap: nowrap; overflow-x: auto; margin-bottom: .5rem; }
  .tl-tools .section-label { margin: 0; flex: none; }
  .tl-tools > button { font-size: .72rem; padding: .22rem .55rem; flex: none; }
  .tl-sep { width: 1px; height: 1rem; background: var(--line-2); flex: none; }
  .add { display: inline-flex; align-items: center; gap: .3rem; flex: none; color: var(--dim); font-size: .72rem; }
  .add button { font-size: .72rem; padding: .22rem .55rem; }
  .timing { display: inline-flex; align-items: center; gap: .3rem; color: var(--dim); font-size: .72rem; }
  .timing input { width: 5.2rem; font-size: .74rem; padding: .2rem .4rem; text-align: right; font-variant-numeric: tabular-nums; }
  .timing .track-name-input { width: 10rem; text-align: left; }
  .timing .track-vol-input { width: 4.5rem; }
  .timing button { font-size: .68rem; padding: .16rem .42rem; }
  .note-add { display: inline-flex; align-items: center; gap: .3rem; flex: none; }
  .note-add .timing input { width: 4rem; }
  .note-badge { color: var(--yellow); font-size: .72rem; font-variant-numeric: tabular-nums; min-width: 2.2ch; }
  .grow { flex: 1; }

  .inspector { display: flex; flex-direction: column; gap: .65rem; }
  .inspector-empty { margin: 0; color: var(--dim); font-size: .74rem; line-height: 1.45; }
  .inspector-head { display: flex; flex-direction: column; gap: .45rem; }
  .inspector-title { display: flex; align-items: center; gap: .45rem; min-width: 0; flex-wrap: wrap; }
  .inspector-title .section-label { margin: 0; }
  .inspector-name { font-size: .8rem; font-weight: 500; color: var(--text); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 24ch; }
  .track-pill { font-size: .66rem; color: var(--muted); background: var(--raised); border: 1px solid var(--line); border-radius: 999px; padding: .08rem .45rem; white-space: nowrap; }
  .inspector-actions { display: flex; align-items: center; gap: .3rem; flex-wrap: wrap; }
  .inspector-actions button { font-size: .7rem; padding: .2rem .48rem; }
  .btn-pair { display: inline-flex; gap: .2rem; }
  .btn-pair button { font-size: .7rem; padding: .2rem .45rem; }
  .inspector-timing { display: flex; align-items: center; gap: .45rem .7rem; flex-wrap: wrap; }
  .inspector-effects { border-top: 1px solid var(--line); padding-top: .6rem; }
  .inspector-effects :global(.effects) { background: none; border: 0; border-radius: 0; box-shadow: none; padding: 0; }
  .track-settings { border-top: 1px solid var(--line); padding-top: .55rem; }
  .track-settings summary { display: flex; align-items: center; justify-content: space-between; gap: .5rem; cursor: pointer; font-size: .72rem; color: var(--muted); user-select: none; list-style: none; }
  .track-settings summary::-webkit-details-marker { display: none; }
  .track-settings summary::before { content: '▸'; margin-right: .4rem; color: var(--dim); transition: transform .15s var(--ease); }
  .track-settings[open] summary::before { content: '▾'; }
  .track-settings summary:hover { color: var(--text); }
  .track-settings[open] summary { margin-bottom: .5rem; }
  .track-row { display: flex; align-items: center; gap: .45rem .6rem; flex-wrap: wrap; }
  .track-row button { font-size: .7rem; padding: .2rem .48rem; }
</style>
