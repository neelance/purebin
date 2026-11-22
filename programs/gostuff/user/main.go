// gostuff exercises the Go runtime: goroutines, channels, a mutex, a
// WaitGroup, a timer, maps, sorting and panic/recover. Output is deterministic.
package main

import (
	"fmt"
	"os"
	"sort"
	"strings"
	"sync"
	"time"
)

// Concurrent prime sieve: one goroutine per prime, connected by channels.
func generate(ch chan<- int) {
	for i := 2; ; i++ {
		ch <- i
	}
}

func filter(in <-chan int, out chan<- int, prime int) {
	for {
		if i := <-in; i%prime != 0 {
			out <- i
		}
	}
}

func primes(n int) []int {
	ch := make(chan int)
	go generate(ch)
	var ps []int
	for i := 0; i < n; i++ {
		p := <-ch
		ps = append(ps, p)
		next := make(chan int)
		go filter(ch, next, p)
		ch = next
	}
	return ps
}

// Worker pool: squares of 1..100 summed through channels.
func sumSquares() int {
	jobs := make(chan int)
	results := make(chan int)
	var wg sync.WaitGroup
	for w := 0; w < 4; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := range jobs {
				results <- j * j
			}
		}()
	}
	go func() {
		for i := 1; i <= 100; i++ {
			jobs <- i
		}
		close(jobs)
	}()
	go func() { wg.Wait(); close(results) }()
	sum := 0
	for r := range results {
		sum += r
	}
	return sum
}

// Shared counter behind a mutex.
func counter() int {
	var mu sync.Mutex
	var wg sync.WaitGroup
	n := 0
	for g := 0; g < 8; g++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := 0; i < 1000; i++ {
				mu.Lock()
				n++
				mu.Unlock()
			}
		}()
	}
	wg.Wait()
	return n
}

func wordCounts(text string) string {
	counts := map[string]int{}
	for _, w := range strings.Fields(strings.ToLower(text)) {
		counts[strings.Trim(w, ".,")]++
	}
	words := make([]string, 0, len(counts))
	for w := range counts {
		words = append(words, w)
	}
	sort.Slice(words, func(i, j int) bool {
		if counts[words[i]] != counts[words[j]] {
			return counts[words[i]] > counts[words[j]]
		}
		return words[i] < words[j]
	})
	var b strings.Builder
	for _, w := range words[:5] {
		fmt.Fprintf(&b, "%s=%d ", w, counts[w])
	}
	return strings.TrimSpace(b.String())
}

func safeDivide(a, b int) (q int, err error) {
	defer func() {
		if r := recover(); r != nil {
			err = fmt.Errorf("recovered: %v", r)
		}
	}()
	return a / b, nil
}

func main() {
	fmt.Println("hello from Go")
	fmt.Println("primes:", primes(20))
	fmt.Println("sum of squares 1..100:", sumSquares())
	fmt.Println("counter:", counter())

	start := time.Now()
	timer := time.After(20 * time.Millisecond)
	<-timer
	fmt.Println("slept at least 20ms:", time.Since(start) >= 20*time.Millisecond)

	fmt.Println("words:", wordCounts("The quick brown fox jumps over the lazy dog. The dog sleeps, the fox runs."))
	if _, err := safeDivide(1, 0); err != nil {
		fmt.Println(err)
	}
	fmt.Fprintln(os.Stderr, "done (this line goes to stderr)")
}
