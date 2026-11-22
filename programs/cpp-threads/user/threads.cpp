// C++ threads on glibc: std::thread (glibc's pthread_create, clone3),
// mutex and condition variable (futexes), an exception carried between
// threads, and thread_local storage. Output doesn't depend on timing.
#include <condition_variable>
#include <exception>
#include <iostream>
#include <mutex>
#include <queue>
#include <stdexcept>
#include <thread>
#include <vector>

thread_local int tl_counter = 0;

int main() {
    std::cout << "Hello from C++ (glibc threads)" << std::endl;

    // Worker threads adding into a shared total under a mutex.
    const int workers = 4;
    long total = 0;
    std::mutex m;
    std::vector<std::thread> threads;
    for (int i = 0; i < workers; i++) {
        threads.emplace_back([&, i] {
            long sum = 0;
            for (int k = 0; k < 100000; k++) sum += k % (i + 2);
            tl_counter += i + 1;
            std::lock_guard<std::mutex> g(m);
            total += sum + tl_counter;
        });
    }
    for (auto &t : threads) t.join();
    std::cout << "sum from " << workers << " threads: " << total << std::endl;

    // Producer and consumer with a condition variable.
    std::queue<int> q;
    std::condition_variable cv;
    bool done = false;
    long consumed = 0;
    std::thread producer([&] {
        for (int i = 1; i <= 1000; i++) {
            {
                std::lock_guard<std::mutex> g(m);
                q.push(i);
            }
            cv.notify_one();
        }
        {
            std::lock_guard<std::mutex> g(m);
            done = true;
        }
        cv.notify_all();
    });
    std::thread consumer([&] {
        std::unique_lock<std::mutex> l(m);
        for (;;) {
            cv.wait(l, [&] { return !q.empty() || done; });
            while (!q.empty()) {
                consumed += q.front();
                q.pop();
            }
            if (done) break;
        }
    });
    producer.join();
    consumer.join();
    std::cout << "consumed: " << consumed << std::endl;

    // An exception thrown in one thread, rethrown in another.
    std::exception_ptr ep;
    std::thread thrower([&] {
        try {
            throw std::runtime_error("thrown in a thread");
        } catch (...) {
            ep = std::current_exception();
        }
    });
    thrower.join();
    try {
        std::rethrow_exception(ep);
    } catch (const std::exception &e) {
        std::cout << "caught in main: " << e.what() << std::endl;
    }

    // Each thread has its own thread_local.
    tl_counter = 42;
    int seen = -1;
    std::thread([&] { seen = tl_counter; }).join();
    std::cout << "thread_local in a new thread: " << seen << ", in main: " << tl_counter << std::endl;
    return 0;
}
