# Synthetic JPEG fixtures

These original geometric test patterns are part of the engine's Apache-2.0
test suite. No real artwork or provider data is used. Generated with local
ImageMagick, not a dependency of the engine or test runner:

```sh
convert -size 24x16 xc:black -fill red -draw 'rectangle 0,0 11,7' \
  -fill lime -draw 'rectangle 12,0 23,7' -fill blue -draw 'rectangle 0,8 11,15' \
  -fill yellow -draw 'rectangle 12,8 23,15' -sampling-factor 2x2 \
  -strip -interlace none -quality 90 color.jpg
convert -size 24x16 gradient: -colorspace gray -strip -interlace none -quality 90 gray.jpg
convert -size 1024x1024 gradient:red-blue -sampling-factor 1x1 \
  -strip -interlace none -quality 95 full.jpg
```

Tests inject synthetic EXIF and other marker segments in memory.
