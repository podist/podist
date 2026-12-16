# SPDX-License-Identifier: GPL-3.0-or-later
"""The F-Droid feature graphic (D94): "podist" in Selawik Light, white on black, from the left
margin like a pivot title. Needs Pillow. Run from the repo root:
python3 docs/design/feature-graphic.py  ->  fastlane/metadata/android/en-US/images/featureGraphic.png
"""
from PIL import Image, ImageDraw, ImageFont

FONT = 'android/app/src/main/res/font/selawik_light.ttf'
OUT = 'fastlane/metadata/android/en-US/images/featureGraphic.png'
W, H, S = 1024, 500, 4  # F-Droid's size; drawn 4x and scaled down for smooth edges

image = Image.new('RGB', (W * S, H * S), (0, 0, 0))
ImageDraw.Draw(image).text(
    (60 * S, 330 * S), 'podist', font=ImageFont.truetype(FONT, 260 * S), fill=(255, 255, 255), anchor='ls'
)
image.resize((W, H), Image.LANCZOS).save(OUT, optimize=True)
