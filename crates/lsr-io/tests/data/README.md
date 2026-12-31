# HAP test clips

Generated with FFmpeg from its built-in `testsrc2` pattern (64×32, 8 fps,
1 s), so they carry no third-party content. `*.f2.rgba` is FFmpeg's own
decode of frame 2 (t = 0.25 s) as raw RGBA, the reference for the decoder
tests.

```sh
SRC='testsrc2=size=64x32:rate=8:duration=1'
ffmpeg -f lavfi -i "$SRC" -c:v hap -format hap hap1.mov
ffmpeg -f lavfi -i "$SRC" -vf "format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='255*X/W'" -c:v hap -format hap_alpha hap_alpha.mov
ffmpeg -f lavfi -i "$SRC" -c:v hap -format hap_q hap_q.mov
ffmpeg -f lavfi -i "$SRC" -c:v hap -format hap -chunks 4 hap1_chunked.mov
ffmpeg -f lavfi -i "$SRC" -c:v hap -format hap -compressor none hap1_raw.mov
for f in hap1 hap_alpha hap_q hap1_chunked hap1_raw; do
  ffmpeg -i $f.mov -frames:v 1 -ss 0.25 -f rawvideo -pix_fmt rgba $f.f2.rgba
done
```

Stills of the same frame:

```sh
ffmpeg -f lavfi -i "$SRC" -vf "select=eq(n\,2)" -frames:v 1 -q:v 2 still.jpg
ffmpeg -f lavfi -i "$SRC" -vf "select=eq(n\,2),format=rgba" -frames:v 1 still.png
```

Clips of more than 8 bits a channel (ProRes 422 HQ, half a second): a dark
ramp of one 10-bit step a column, and four grey patches each in HLG (signal
0, 0.5, 0.75, 1) and PQ (0, 0.3, 0.5807, 0.7518; the third is HDR reference
white, 203 cd/m², in both):

```sh
mk() { ffmpeg -f lavfi -i "nullsrc=size=64x32:rate=8:duration=0.5,format=yuv422p10le,geq=lum='${1}':cb=512:cr=512,setparams=range=tv:color_primaries=${2}:color_trc=${3}:colorspace=${4}" -c:v prores_ks -profile:v 3 -color_primaries ${2} -color_trc ${3} -colorspace ${4} -color_range tv "${5}"; }
patches() { echo "64+876*if(lt(X\,16)\,${1}\,if(lt(X\,32)\,${2}\,if(lt(X\,48)\,${3}\,${4})))"; }
mk "64+X" bt709 bt709 bt709 deep.mov
mk "$(patches 0 0.5 0.75 1)" bt2020 arib-std-b67 bt2020nc hlg.mov
mk "$(patches 0 0.3 0.5807 0.7518)" bt2020 smpte2084 bt2020nc pq.mov
```
