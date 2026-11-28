# goals

Three Lua programs (`programs/lua`'s binary, linked); the harness names
two with `k.once`, in order. The third, added last, isn't named: it
never starts. The kernel exits with the last named program's status
(`last.lua` exits with 3), not the last added one's.

No shortcuts beyond `programs/lua`'s.
