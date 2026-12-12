lexer grammar RefCommands;

tokens { X }

B : A 'b' ;
A : [a] -> type(X) ;
D : C 'd' ;
C : [c] -> type(X), channel(HIDDEN) ;
F : E 'f' ;
fragment E : 'e' -> skip ;
H : G 'h' ;
fragment G : 'g' -> pushMode(M) ;

WORD : 'w' ;
SEP  : ' ' -> skip ;
P : Q 'p' -> channel(HIDDEN) ;
Q : [q] -> type(X) ;
R : S 'r' ;
S : [s] -> channel(HIDDEN) ;
T : U 't' ;
U : [u] -> more ;
NEST : '(' NEST? ')' -> pushMode(M) ;
AMBIG : 'i'+ (AMBIG 'j')? -> pushMode(M) ;

mode M;
M_WORD : 'w' ;
M_SEP  : ' ' -> skip ;
