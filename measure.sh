#!/bin/zsh
# Opens a clip in the release build and samples processor use and memory. Usage: ./measure.sh clip.mp4
cd "${0:h}"
./target/release/climber-tracker "$@" > bench.log 2>&1 & P=$!
for i in {1..150}; do
  kill -0 $P 2>/dev/null || break
  sleep 1
  (( i % 8 == 0 )) && ps -o %cpu=,rss= -p $P | awk -v t=$i '{printf "  at %d s: %d%% cpu, %d MB\n", t, $1, $2/1024}'
done
kill -0 $P 2>/dev/null && { echo "still running after 150 s, stopping it"; kill $P; }
cat bench.log
