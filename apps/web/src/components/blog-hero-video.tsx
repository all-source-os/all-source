import Image from "next/image";

type BlogHeroProps = {
  title: string;
  image?: string;
  video?: string;
  videoPoster?: string;
};

/**
 * A post with a film plays it from the hero, in place, so the reader never
 * scrolls or leaves the page to watch it. Without a film the hero is the
 * zoomable cover image.
 */
export function BlogHero({ title, image, video, videoPoster }: BlogHeroProps) {
  if (video) {
    return (
      <div className="mb-8">
        {/* biome-ignore lint/a11y/useMediaCaption: films carry on-screen text; no caption track exists */}
        <video
          controls
          playsInline
          preload="metadata"
          poster={videoPoster || image}
          src={video}
          aria-label={`Film: ${title}`}
          width={1280}
          height={720}
          className="w-full h-auto aspect-video rounded-lg border shadow-md bg-black"
        />
      </div>
    );
  }
  if (!image) return null;
  return (
    <div className="mb-8">
      <Image
        width={1920}
        height={1080}
        src={image}
        alt={title}
        data-zoom-image
        role="button"
        tabIndex={0}
        aria-label={`Zoom: ${title}`}
        className="w-full h-auto cursor-zoom-in rounded-lg border shadow-md"
      />
    </div>
  );
}
