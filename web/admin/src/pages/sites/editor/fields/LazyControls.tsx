/**
 * The field controls that load as chunks of their own, so the shared
 * `fields` chunk stays under its budget (`web/admin/PERF.md`): the content
 * blocks' item and item-media controls, the IIIF manifest source, which only
 * the IIIF presentation block uses, and the asset picker with its upload
 * control. Each chunk loads the first time a form shows one of its kinds; the
 * form says it is loading meanwhile.
 */
import type { ReactElement } from "react";
import { Suspense } from "react";
import { lazyInPlace } from "../../../../app/lazy-part";
import { ControlLoading } from "./ControlLoading";
import type { AssetPickerProps } from "./AssetPicker";
import type { ContentControlProps } from "./contentControls";
import type { FocalPointControlProps } from "./focalPointControl";
import type { ManifestSourceFieldProps } from "./ManifestSourceField";

const loadContent = () => import("./contentControls");
const loadManifestSource = () => import("./ManifestSourceField");
const loadAssetPicker = () => import("./AssetPicker");
const loadFocalPoint = () => import("./focalPointControl");

/**
 * The site's role colours, which a colour field loads for its swatches: the
 * theme resolver is too large for this chunk (PERF.md, Decision 10).
 */
export const loadPalette = (): Promise<typeof import("./sitePalette")> =>
  import("./sitePalette");

/**
 * Load every control chunk now. A test that renders a form awaits this first:
 * a chunk still loading when a test file ends makes vitest fail the whole run.
 */
export const loadControls = async (): Promise<void> => {
  await Promise.all([
    loadContent(),
    loadManifestSource(),
    loadAssetPicker(),
    loadFocalPoint(),
    loadPalette(),
  ]);
};

const ContentControl = lazyInPlace(() =>
  loadContent().then((module) => module.ContentControl),
);

const ManifestSource = lazyInPlace(() =>
  loadManifestSource().then((module) => module.ManifestSourceField),
);

const AssetPicker = lazyInPlace(() =>
  loadAssetPicker().then((module) => module.AssetPicker),
);

const FocalPoint = lazyInPlace(() =>
  loadFocalPoint().then((module) => module.FocalPointControl),
);

export const LazyContentControl = (
  props: ContentControlProps,
): ReactElement => (
  <Suspense fallback={<ControlLoading />}>
    <ContentControl {...props} />
  </Suspense>
);

export const LazyManifestSourceField = (
  props: ManifestSourceFieldProps,
): ReactElement => (
  <Suspense fallback={<ControlLoading />}>
    <ManifestSource {...props} />
  </Suspense>
);

export const LazyAssetPicker = (props: AssetPickerProps): ReactElement => (
  <Suspense fallback={<ControlLoading />}>
    <AssetPicker {...props} />
  </Suspense>
);

export const LazyFocalPointControl = (
  props: FocalPointControlProps,
): ReactElement => (
  <Suspense fallback={<ControlLoading />}>
    <FocalPoint {...props} />
  </Suspense>
);
